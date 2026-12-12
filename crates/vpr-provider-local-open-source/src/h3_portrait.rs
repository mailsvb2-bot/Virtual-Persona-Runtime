//! Optional private local image slot. Never embed image bytes in graph history.
use super::{H3Clip, ProviderError, Value, invalid, unavailable, unique_node};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub(super) struct Portrait {
    node: String,
    pub(super) directory: PathBuf,
    load: Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>,
}

fn private_directory(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        path.parent() == Some(Path::new("/dev/shm"))
            && path.canonicalize().is_ok_and(|p| p == path)
            && std::fs::symlink_metadata(path).is_ok_and(|m| {
                m.is_dir()
                    && m.mode() & 0o777 == 0o700
                    && std::fs::metadata("/proc/self").is_ok_and(|me| me.uid() == m.uid())
            })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

impl Portrait {
    pub(super) fn stage(
        &self,
        graph: &mut Value,
        job: &str,
    ) -> Result<tempfile::NamedTempFile, ProviderError> {
        if !private_directory(&self.directory) {
            return Err(invalid());
        }
        let bytes = (self.load)().ok_or_else(invalid)?;
        let mut file = tempfile::Builder::new()
            .prefix(&format!("vpr-h3-{job}"))
            .rand_bytes(0)
            .suffix(".png")
            .tempfile_in(&self.directory)
            .map_err(|_| unavailable())?;
        file.write_all(&bytes).map_err(|_| unavailable())?;
        graph[&self.node]["inputs"]["image"] = Value::String(
            file.path()
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(invalid)?
                .to_owned(),
        );
        Ok(file)
    }
}

fn reaches(graph: &Value, root: &str, target: &str) -> bool {
    let mut pending = vec![root.to_owned()];
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(inputs) = graph[&id]["inputs"].as_object() {
            for value in inputs.values() {
                if let Some(link) = value.as_array()
                    && link.len() == 2
                    && link[1].is_u64()
                    && let Some(source) = link[0].as_str()
                {
                    if source == target && link[1] == 0 {
                        return true;
                    }
                    pending.push(source.to_owned());
                }
            }
        }
    }
    false
}

impl H3Clip {
    /// Bind one reviewed image slot upstream of the H3 generator and output.
    /// # Errors
    /// Rejects unconnected, duplicate or unsafe input locations.
    pub fn with_portrait(
        mut self,
        directory: PathBuf,
        load: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Result<Self, ProviderError> {
        let nodes = self.graph.as_object().ok_or_else(invalid)?;
        let node = unique_node(nodes, "LoadImage", "image", "__VPR_PORTRAIT__")?;
        if !private_directory(&directory)
            || nodes
                .values()
                .filter(|n| n["class_type"] == "LoadImage")
                .count()
                != 1
            || !nodes.iter().any(|(id, n)| {
                n["class_type"] == "MiniMaxH3ImageToVideo"
                    && reaches(&self.graph, id, &node)
                    && reaches(&self.graph, &self.output_node, id)
            })
        {
            return Err(invalid());
        }
        self.portrait = Some(Portrait {
            node,
            directory,
            load: Box::new(load),
        });
        Ok(self)
    }
}

/// Remove only the portrait associated with a verified, stopped journal entry.
/// # Errors
/// Denies unsafe directories, invalid job IDs or failed removal.
pub fn cleanup_portrait(directory: &Path, job: &str) -> Result<(), ProviderError> {
    if !private_directory(directory) || !super::valid_job_id(job) {
        return Err(invalid());
    }
    match std::fs::remove_file(directory.join(format!("vpr-h3-{job}.png"))) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(unavailable()),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    const JOB: &str = "aaaa1111-0000-0000-0000-000000000000";

    #[test]
    fn staging_is_private_job_bound_and_recoverable() {
        let dir = tempfile::tempdir_in("/dev/shm").unwrap();
        let path = dir.path();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let graph = json!({
            "1":{"class_type":"LoadImage","inputs":{"image":"__VPR_PORTRAIT__"}},
            "2":{"class_type":"MiniMaxH3ImageToVideo","inputs":{"image":["1",0]}},
            "3":{"class_type":"SaveVideo","inputs":{"filename_prefix":"__VPR_OUTPUT_PREFIX__","video":["2",0]}},
            "4":{"class_type":"MiniMaxH3RefModsLoader"},
            "5":{"class_type":"MiniMaxH3RefModApply"},
            "6":{"class_type":"VAEDecodeAudio"},
            "7":{"class_type":"CreateVideo"},
            "8":{"class_type":"PrimitiveStringMultiline","inputs":{"value":"__VPR_SCRIPT__"}}
        });
        let clip = |g| {
            H3Clip::new(
                "http://127.0.0.1:8188/",
                g,
                "person".into(),
                JOB.into(),
                path.join("journal"),
                path.into(),
            )
            .unwrap()
            .with_portrait(path.into(), || Some(vec![12, 34]))
        };
        let mut detached = graph.clone();
        detached["2"]["inputs"]["image"] = json!(["1", 1]);
        assert!(clip(detached).is_err());
        let provider = clip(graph.clone()).unwrap();
        let portrait = provider.portrait.unwrap();
        let mut request = graph.clone();
        let file = portrait.stage(&mut request, JOB).unwrap();
        assert_eq!(std::fs::read(file.path()).unwrap(), [12, 34]);
        assert_eq!(request["1"]["inputs"]["image"], format!("vpr-h3-{JOB}.png"));
        assert!(portrait.stage(&mut request, JOB).is_err());
        let (_, orphan) = file.keep().unwrap();
        assert!(cleanup_portrait(path, "../other").is_err());
        cleanup_portrait(path, JOB).unwrap();
        assert!(!orphan.exists());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(clip(graph).is_err());
    }
}
