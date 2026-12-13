//! Private `ComfyUI` H3 adapter. Only operator-approved API graphs are accepted.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[path = "h3_job_lifecycle.rs"]
mod lifecycle;
#[path = "h3_supervisor.rs"]
mod supervisor;
pub use lifecycle::cleanup_recovered_h3_job;
pub use supervisor::recover_h3_job_stop;

use reqwest::{Url, blocking::Client};
use serde_json::{Value, json};
use vpr_integration::{
    CancellationProbe, MAX_NATIVE_CLIP_BYTES, NativeClip, NativeClipPort, ProviderDescriptor,
    ProviderError, ProviderErrorKind, UsageEvidence, build_direct_provider_http_client,
    read_bounded_provider_body,
};

const MAX_JSON: usize = 2 * 1024 * 1024;
const MAX_WAIT: Duration = Duration::from_secs(300);

pub struct H3Clip {
    client: Client,
    endpoint: Url,
    graph: Value,
    prompt_node: String,
    output_node: String,
    representation: String,
    job_id: String,
    journal: PathBuf,
    output_directory: PathBuf,
    portrait: Option<Portrait>,
    attempted: AtomicBool,
    stopped: AtomicBool,
}

#[path = "h3_portrait.rs"]
mod portrait;
use portrait::Portrait;
pub use portrait::cleanup_portrait;

impl H3Clip {
    /// Configure an isolated local worker and a reviewed, fixed H3 API workflow.
    /// # Errors
    /// Rejects network endpoints, missing references and invalid workflow slots.
    pub fn new(
        endpoint: &str,
        graph: Value,
        representation: String,
        job_id: String,
        journal: PathBuf,
        output_directory: PathBuf,
    ) -> Result<Self, ProviderError> {
        let endpoint = Url::parse(endpoint).map_err(|_| invalid())?;
        if endpoint.scheme() != "http"
            || endpoint.host_str() != Some("127.0.0.1")
            || endpoint.port().is_none()
            || endpoint.path() != "/"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || representation.trim().is_empty()
            || !valid_job_id(&job_id)
            || !journal.is_absolute()
            || !output_directory.is_absolute()
            || !std::fs::symlink_metadata(&output_directory).is_ok_and(|meta| meta.is_dir())
        {
            return Err(invalid());
        }
        let nodes = graph.as_object().ok_or_else(invalid)?;
        let prompt_node =
            unique_node(nodes, "PrimitiveStringMultiline", "value", "__VPR_SCRIPT__")?;
        let output_node = unique_node(
            nodes,
            "SaveVideo",
            "filename_prefix",
            "__VPR_OUTPUT_PREFIX__",
        )?;
        if ![
            "MiniMaxH3ImageToVideo",
            "MiniMaxH3RefModsLoader",
            "MiniMaxH3RefModApply",
            "VAEDecodeAudio",
            "CreateVideo",
        ]
        .iter()
        .all(|kind| nodes.values().any(|node| node["class_type"] == *kind))
        {
            return Err(invalid());
        }
        let client =
            build_direct_provider_http_client(Duration::from_secs(2)).map_err(|_| unavailable())?;
        Ok(Self {
            client,
            endpoint,
            graph,
            prompt_node,
            output_node,
            representation,
            job_id,
            journal,
            output_directory,
            portrait: None,
            attempted: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        })
    }

    fn financial_duration(cancellation: &dyn CancellationProbe) -> Result<Duration, ProviderError> {
        match cancellation.financial_dispatch_limit() {
            Some(vpr_integration::FinancialDispatchLimit::AvatarSessionMillis(ms)) if ms > 0 => {
                Ok(Duration::from_millis(ms))
            }
            _ => Err(ProviderError {
                kind: ProviderErrorKind::PolicyDenied,
                retryable: false,
            }),
        }
    }

    fn url(&self, path: &str) -> Result<Url, ProviderError> {
        self.endpoint.join(path).map_err(|_| invalid())
    }

    fn request_json(
        request: reqwest::blocking::RequestBuilder,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Value, ProviderError> {
        check(cancellation)?;
        let response = request
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|_| unavailable())?;
        let body = read_bounded_provider_body(response, MAX_JSON, Some(cancellation))?;
        serde_json::from_slice(&body).map_err(|_| invalid())
    }

    fn run(
        &self,
        prompt: &str,
        cancellation: &dyn CancellationProbe,
        deadline: Instant,
    ) -> Result<NativeClip, ProviderError> {
        loop {
            check(cancellation)?;
            if Instant::now() >= deadline {
                return Err(ProviderError {
                    kind: ProviderErrorKind::Timeout,
                    retryable: false,
                });
            }
            if self
                .client
                .get(self.url("queue")?)
                .send()
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        check(cancellation)?;
        if Instant::now() >= deadline {
            return Err(unavailable());
        }
        let mut graph = self.graph.clone();
        // Stage only after the canonical financial and cancellation checks.
        let _input = self
            .portrait
            .as_ref()
            .map(|p| p.stage(&mut graph, &self.job_id))
            .transpose()?;
        check(cancellation)?;
        if Instant::now() >= deadline {
            return Err(unavailable());
        }
        let prefix = format!("vpr-h3-{}", self.job_id);
        graph[&self.prompt_node]["inputs"]["value"] = json!(prompt);
        graph[&self.output_node]["inputs"]["filename_prefix"] = json!(prefix);
        let accepted = Self::request_json(
            self.client.post(self.url("prompt")?).json(&json!({
                "prompt": graph,
                "prompt_id": self.job_id,
            })),
            cancellation,
        )?;
        if accepted["prompt_id"] != self.job_id {
            return Err(invalid());
        }
        loop {
            check(cancellation)?;
            if Instant::now() >= deadline {
                return Err(ProviderError {
                    kind: ProviderErrorKind::Timeout,
                    retryable: false,
                });
            }
            let history = Self::request_json(
                self.client
                    .get(self.url(&format!("history/{}", self.job_id))?),
                cancellation,
            )?;
            if let Some(record) = history.get(&self.job_id) {
                let clip = self.download(record, &prefix, cancellation)?;
                if Instant::now() >= deadline {
                    return Err(ProviderError {
                        kind: ProviderErrorKind::Timeout,
                        retryable: false,
                    });
                }
                return Ok(clip);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn download(
        &self,
        record: &Value,
        prefix: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<NativeClip, ProviderError> {
        if record["status"]["completed"] != true || record["status"]["status_str"] != "success" {
            return Err(invalid());
        }
        let output = &record["outputs"][&self.output_node];
        let files = output["images"]
            .as_array()
            .or_else(|| output["videos"].as_array())
            .ok_or_else(invalid)?;
        if files.len() != 1 {
            return Err(invalid());
        }
        let file = &files[0];
        let filename = file["filename"].as_str().ok_or_else(invalid)?;
        if !filename.starts_with(&format!("{prefix}_"))
            || !std::path::Path::new(filename)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
            || !filename
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            || file["subfolder"] != ""
            || file["type"] != "output"
        {
            return Err(invalid());
        }
        check(cancellation)?;
        let response = self
            .client
            .get(self.url("view")?)
            .query(&[("filename", filename), ("type", "output")])
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|_| unavailable())?;
        let mp4 = read_bounded_provider_body(response, MAX_NATIVE_CLIP_BYTES, Some(cancellation))?;
        check(cancellation)?;
        if mp4.get(4..8) != Some(b"ftyp") {
            return Err(invalid());
        }
        Ok(NativeClip {
            mp4,
            usage: UsageEvidence::default(),
        })
    }
}

impl NativeClipPort for H3Clip {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider: "minimax-h3-comfyui".to_owned(),
            model: "h3-ref2va".to_owned(),
            representation: Some(self.representation.clone()),
        }
    }

    fn reserved_job_identity(&self, operation_id: &str) -> Option<&str> {
        (self.job_id.replace('-', "") == operation_id).then_some(self.job_id.as_str())
    }

    fn confirmed_job_stop(&self, operation_id: &str) -> bool {
        self.reserved_job_identity(operation_id).is_some() && self.stopped.load(Ordering::Acquire)
    }

    fn acknowledge_durable_stop(&self, operation_id: &str) -> Result<(), ProviderError> {
        if !self.confirmed_job_stop(operation_id) {
            return Err(invalid());
        }
        self.release_stopped_job()
    }

    fn generate(
        &self,
        prompt: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<NativeClip, ProviderError> {
        if cancellation
            .accounting_operation_id()
            .and_then(|id| self.reserved_job_identity(id))
            .is_none()
            || self.attempted.swap(true, Ordering::AcqRel)
        {
            return Err(invalid());
        }
        self.acquire_job()?;
        let duration =
            match check(cancellation).and_then(|()| Self::financial_duration(cancellation)) {
                Ok(duration) => MAX_WAIT.min(duration),
                Err(error) => {
                    self.supervisor_command("recover", Duration::ZERO)?;
                    self.stopped.store(true, Ordering::Release);
                    return Err(error);
                }
            };
        if let Err(error) = check(cancellation) {
            // The exact journal is already durable. Verify that the dedicated
            // worker is stopped before handing STOP to the financial owner.
            self.supervisor_command("recover", Duration::ZERO)?;
            self.stopped.store(true, Ordering::Release);
            return Err(error);
        }
        let started = Instant::now();
        if let Err(error) = self.supervisor_command("arm", duration) {
            // A lost ARM response is not proof of failure to start.
            // Recover only this exact job; do not retry ARM.
            self.supervisor_command("recover", Duration::ZERO)?;
            self.stopped.store(true, Ordering::Release);
            return Err(error);
        }
        let deadline = started + duration;
        let result = self.run(prompt, cancellation, deadline);
        // Always stop the dedicated process, even on cancellation or failed cleanup.
        let cleanup = if result.is_ok() {
            if self.completed_job_is_quiescent() {
                self.purge_completed_job(&self.job_id)
            } else {
                Err(unavailable())
            }
        } else {
            // Do not wait for a hung worker's HTTP cancellation endpoint.
            // The dedicated process supervisor is the STOP authority.
            Ok(())
        };
        self.supervisor_command("stop", Duration::ZERO)?;
        self.stopped.store(true, Ordering::Release);
        self.remove_job_outputs(&self.job_id)?;
        // The journal remains until the canonical ledger acknowledges STOP.
        // Dropping the hold does not remove its durable file.
        cleanup?;
        result
    }
}

fn unique_node(
    nodes: &serde_json::Map<String, Value>,
    kind: &str,
    input: &str,
    marker: &str,
) -> Result<String, ProviderError> {
    let mut matching = nodes
        .iter()
        .filter(|(_, node)| node["class_type"] == kind && node["inputs"][input] == marker);
    let (id, _) = matching.next().ok_or_else(invalid)?;
    if matching.next().is_some() {
        return Err(invalid());
    }
    Ok(id.clone())
}

fn valid_job_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
            }
        })
}

fn check(cancellation: &dyn CancellationProbe) -> Result<(), ProviderError> {
    if cancellation.is_cancelled() {
        Err(ProviderError {
            kind: ProviderErrorKind::Cancelled,
            retryable: false,
        })
    } else {
        Ok(())
    }
}

fn invalid() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::InvalidResponse,
        retryable: false,
    }
}

fn unavailable() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::Unavailable,
        retryable: false,
    }
}
