//! Durable single-flight hold for a dedicated local H3 worker.
#[cfg(unix)]
use std::fs::File;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use vpr_integration::{ProviderError, read_bounded_provider_body};

use super::{H3Clip, MAX_JSON, unavailable, valid_job_id};

pub(super) struct JobHold {
    path: PathBuf,
}

impl JobHold {
    pub(super) fn acquire(path: &Path, id: &str) -> Result<Self, ProviderError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|_| unavailable())?;
        // Never erase a partially written hold on failure: admission is uncertain.
        file.write_all(id.as_bytes()).map_err(|_| unavailable())?;
        file.sync_all().map_err(|_| unavailable())?;
        #[cfg(unix)]
        sync_parent(path)?;
        Ok(Self {
            path: path.to_owned(),
        })
    }

    pub(super) fn release(self) -> Result<(), ProviderError> {
        std::fs::remove_file(&self.path).map_err(|_| unavailable())?;
        #[cfg(unix)]
        sync_parent(&self.path)?;
        Ok(())
    }
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), ProviderError> {
    File::open(path.parent().ok_or_else(unavailable)?)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| unavailable())
}

impl H3Clip {
    // Called only while the existing owner voice admission is held.
    // The dedicated worker and journal have a single runtime owner.
    pub(super) fn acquire_job(&self) -> Result<JobHold, ProviderError> {
        match std::fs::symlink_metadata(&self.journal) {
            Ok(meta) if meta.is_file() && meta.len() == 36 => {
                let mut file = OpenOptions::new()
                    .read(true)
                    .open(&self.journal)
                    .map_err(|_| unavailable())?;
                let mut raw = [0_u8; 36];
                file.read_exact(&mut raw).map_err(|_| unavailable())?;
                if file.read(&mut [0_u8; 1]).map_err(|_| unavailable())? != 0 {
                    return Err(unavailable());
                }
                let id = std::str::from_utf8(&raw).map_err(|_| unavailable())?;
                if !valid_job_id(id) || !self.job_is_terminal(id) || !self.queue_excludes_job(id) {
                    return Err(unavailable());
                }
                self.purge_completed_job(id)?;
                // Do not recover merely from an empty queue: submission could
                // have been lost. The exact terminal history is mandatory.
                JobHold {
                    path: self.journal.clone(),
                }
                .release()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(unavailable()),
        }
        JobHold::acquire(&self.journal, &self.job_id)
    }

    // Only the dedicated, operator-configured output directory is scanned.
    // Never delete arbitrary paths supplied by worker history.
    pub(super) fn remove_job_outputs(&self, id: &str) -> Result<(), ProviderError> {
        if !valid_job_id(id) {
            return Err(unavailable());
        }
        let prefix = format!("vpr-h3-{id}_");
        for entry in std::fs::read_dir(&self.output_directory).map_err(|_| unavailable())? {
            let entry = entry.map_err(|_| unavailable())?;
            if !entry.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            if !entry.file_type().map_err(|_| unavailable())?.is_file() {
                return Err(unavailable());
            }
            std::fs::remove_file(entry.path()).map_err(|_| unavailable())?;
        }
        Ok(())
    }

    // Dedicated worker only: no global free or history deletion on a shared queue.
    // The durable job hold remains until cleanup succeeds.
    pub(super) fn purge_completed_job(&self, id: &str) -> Result<(), ProviderError> {
        if !valid_job_id(id) || !self.worker_is_idle() {
            return Err(unavailable());
        }
        self.remove_job_outputs(id)?;
        self.client
            .post(self.url("free")?)
            .json(&serde_json::json!({"unload_models": true, "free_memory": true}))
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|_| unavailable())?;
        // ComfyUI's /free acknowledges a request, not physical VRAM release.
        // Delete the exact job's prompt/history only, not the entire history.
        self.client
            .post(self.url("history")?)
            .json(&serde_json::json!({"delete": [id]}))
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|_| unavailable())?;
        if !self.worker_is_idle()
            || !self
                .worker_json(&format!("history/{id}"))
                .is_some_and(|history| {
                    history
                        .as_object()
                        .is_some_and(serde_json::Map::is_empty)
                })
        {
            return Err(unavailable());
        }
        Ok(())
    }

    fn worker_is_idle(&self) -> bool {
        self.worker_json("queue").is_some_and(|queue| {
            ["queue_running", "queue_pending"]
                .iter()
                .all(|key| queue[*key].as_array().is_some_and(Vec::is_empty))
        })
    }

    fn worker_json(&self, path: &str) -> Option<Value> {
        let response = self.client.get(self.url(path).ok()?).send().ok()?;
        let response = response.error_for_status().ok()?;
        let raw = read_bounded_provider_body(response, MAX_JSON, None).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    fn job_is_terminal(&self, id: &str) -> bool {
        let Some(history) = self.worker_json(&format!("history/{id}")) else {
            return false;
        };
        let status = &history[id]["status"];
        status["completed"] == true || status["status_str"] == "error"
    }

    fn queue_excludes_job(&self, job_id: &str) -> bool {
        let Some(queue) = self.worker_json("queue") else {
            return false;
        };
        ["queue_running", "queue_pending"].iter().all(|key| {
            queue[*key].as_array().is_some_and(|items| {
                items.iter().all(|item| {
                    item.get(1)
                        .and_then(Value::as_str)
                        .is_some_and(|id| id != job_id)
                })
            })
        })
    }

    pub(super) fn completed_job_is_quiescent(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if self.job_is_terminal(&self.job_id) && self.queue_excludes_job(&self.job_id) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub(super) fn cancel_and_confirm(&self) -> bool {
        // Only the exact job may be cancelled; a 2xx alone proves nothing.
        let acknowledged = self
            .url(&format!("api/jobs/{}/cancel", self.job_id))
            .ok()
            .and_then(|url| self.client.post(url).send().ok())
            .and_then(|response| response.error_for_status().ok())
            .and_then(|response| read_bounded_provider_body(response, MAX_JSON, None).ok())
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .is_some_and(|body| body["cancelled"] == true);
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            // History can be published before the running queue is drained.
            // Require both terminal evidence (or targeted cancel ACK) and
            // absence from both queues before releasing the durable hold.
            if (self.job_is_terminal(&self.job_id) || acknowledged)
                && self.queue_excludes_job(&self.job_id)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}
