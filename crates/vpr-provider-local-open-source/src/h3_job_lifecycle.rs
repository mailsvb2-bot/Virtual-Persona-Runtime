//! Durable single-flight hold for a dedicated local H3 worker.
use std::fs::OpenOptions;
#[cfg(unix)]
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use vpr_integration::{ProviderError, read_bounded_provider_body};

use super::{H3Clip, MAX_JSON, unavailable};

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
        sync_parent(path)?;
        Ok(Self {
            path: path.to_owned(),
        })
    }

    pub(super) fn release(self) -> Result<(), ProviderError> {
        std::fs::remove_file(&self.path).map_err(|_| unavailable())?;
        sync_parent(&self.path)
    }
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), ProviderError> {
    File::open(path.parent().ok_or_else(unavailable)?)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| unavailable())
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> Result<(), ProviderError> {
    Ok(())
}

impl H3Clip {
    fn worker_json(&self, path: &str) -> Option<Value> {
        let response = self.client.get(self.url(path).ok()?).send().ok()?;
        let response = response.error_for_status().ok()?;
        let raw = read_bounded_provider_body(response, MAX_JSON, None).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    fn job_is_terminal(&self) -> bool {
        let Some(history) = self.worker_json(&format!("history/{}", self.job_id)) else {
            return false;
        };
        let status = &history[&self.job_id]["status"];
        status["completed"] == true || status["status_str"] == "error"
    }

    fn queue_excludes_job(&self) -> bool {
        let Some(queue) = self.worker_json("queue") else {
            return false;
        };
        ["queue_running", "queue_pending"].iter().all(|key| {
            queue[*key].as_array().is_some_and(|items| {
                items.iter().all(|item| {
                    item.get(1)
                        .and_then(Value::as_str)
                        .is_some_and(|id| id != self.job_id)
                })
            })
        })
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
            if self.job_is_terminal() || (acknowledged && self.queue_excludes_job()) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}
