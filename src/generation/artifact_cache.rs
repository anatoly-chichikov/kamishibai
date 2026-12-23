//! Persistent filesystem cache helpers for media artifacts.

use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use tempfile::Builder;

use crate::session::StateFailure;

/// Canonical filename of the card-meta JSON inside one card's cache folder.
pub const META_FILE: &str = "meta.json";
/// Canonical filename of the manga scene JSON inside one card's cache folder.
pub const SCENE_FILE: &str = "scene.json";
/// Canonical filename of the native-speaker WAV inside one card's cache folder.
pub const VOICE_FILE: &str = "audio.wav";
/// Canonical filename of the manga picture JPEG inside one card's cache folder.
pub const ILLUSTRATION_FILE: &str = "picture.jpg";
/// Canonical filename of the card-meta request cost sidecar.
pub const META_COST_FILE: &str = "meta.cost.json";
/// Canonical filename of the native-speaker request cost sidecar.
pub const VOICE_COST_FILE: &str = "audio.cost.json";
/// Canonical filename of the manga scene request cost sidecar.
pub const SCENE_COST_FILE: &str = "scene.cost.json";
/// Canonical filename of the manga picture request cost sidecar.
pub const ILLUSTRATION_COST_FILE: &str = "picture.cost.json";
/// Canonical filename of the durable manga picture request counter.
pub const PICTURE_REQUESTS_FILE: &str = "picture.requests.json";
/// Canonical filename of the latest durably reserved scene-attempt index.
pub const SCENE_ATTEMPT_FILE: &str = "scene-attempt.json";
/// Durable moderation decision selecting the plugged gentle world for this visual revision.
/// Experimental embedding API; compatibility is not guaranteed.
pub const SOFT_FILE: &str = "soft.json";
/// Legacy visual revision marker removed when explicitly dropping artifacts.
pub const LEGACY_VISUAL_REVISION_FILE: &str = "visual.revision";
/// Directory that archives immutable image attempts and their verdicts.
pub const IMAGE_ATTEMPTS_DIRECTORY: &str = "attempts";
/// Directory that groups immutable visual-policy cache revisions.
pub const VISUAL_DIRECTORY: &str = "visual";
/// Advisory lock filename for one visual-policy revision.
pub const VISUAL_LOCK_FILE: &str = "visual.lock";
/// Maximum time one root artifact waits for another producer of the same stage.
pub(crate) const ROOT_STAGE_LOCK_TIMEOUT: Duration = Duration::from_secs(330);
/// Maximum time one artifact attempt waits for another visual producer.
pub const VISUAL_LOCK_TIMEOUT: Duration = Duration::from_secs(330);

const LOCK_POLL: Duration = Duration::from_millis(25);
const LOCK_DIRECTORY: &str = ".artifact-locks";
const META_LOCK_FILE: &str = "meta.lock";
const VOICE_LOCK_FILE: &str = "audio.lock";
const RELEASE_120_VISUAL_REVISION: &str =
    "7af429ca9fbf193469b715aca4707bdfdde09f6f68c1dcdeb332fd55503a3323";
const PREVIOUS_VISUAL_RETIRED_FILE: &str = "previous-visual.retired";

#[derive(Clone, Debug, Eq, PartialEq)]
enum CommitPlan {
    Failing {
        count: Rc<RefCell<usize>>,
        index: usize,
    },
    Normal,
}

/// Persistent cache rooted in one directory and named subdirectory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cache {
    root: PathBuf,
    path: PathBuf,
    plan: CommitPlan,
}

/// Held exclusive lease for one visual-policy revision cache.
#[derive(Debug)]
pub struct VisualGuard {
    _file: File,
}

/// Root artifact stages whose cache transactions require independent leases.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RootStage {
    /// Card metadata persisted directly in one content-addressed card cell.
    Meta,
    /// Spoken audio persisted directly in one content-addressed card cell.
    Voice,
}

impl RootStage {
    fn filename(self) -> &'static str {
        match self {
            Self::Meta => META_LOCK_FILE,
            Self::Voice => VOICE_LOCK_FILE,
        }
    }
}

/// Held exclusive lease for one root artifact stage in a card cell.
#[derive(Debug)]
pub(crate) struct RootStageGuard {
    _file: File,
}

impl Cache {
    /// Create one persistent cache directory handle.
    pub fn new(name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            path: root.join(name.into()),
            root,
            plan: CommitPlan::Normal,
        }
    }

    /// Create one cache handle that fails one selected commit call.
    pub fn failing(name: impl Into<String>, root: impl Into<PathBuf>, index: usize) -> Self {
        let root = root.into();
        Self {
            path: root.join(name.into()),
            root,
            plan: CommitPlan::Failing {
                count: Rc::new(RefCell::new(0)),
                index,
            },
        }
    }

    /// Return the root cache directory.
    pub fn root(&self) -> PathBuf {
        self.root.clone()
    }

    /// Return the named cache directory.
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    /// Resolve the content-addressed visual cache for one SHA-256 policy revision.
    pub fn visual(&self, revision: &str) -> Result<Self> {
        if revision.len() != 64 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("visual revision must be exactly 64 hexadecimal characters");
        }
        Ok(Self {
            root: self.root.clone(),
            path: self.path.join(VISUAL_DIRECTORY).join(revision),
            plan: self.plan.clone(),
        })
    }

    /// Locate the supported visual revision from release 1.20.
    pub(crate) fn previous_visual(&self) -> Result<Self> {
        self.visual(RELEASE_120_VISUAL_REVISION)
    }

    /// Prefer complete current visuals, falling back to an intact, compatible old pair.
    pub(crate) fn visual_for_read(&self) -> Result<Self> {
        let current = self.visual(super::visual_revision())?;
        if !current.accepts_previous_visual() || current.visual_complete() {
            return Ok(current);
        }
        let previous = self.previous_visual()?;
        Ok(if previous.visual_complete() {
            previous
        } else {
            current
        })
    }

    /// Return whether the scene satisfies the minimum production structure.
    pub(crate) fn scene_valid(&self) -> bool {
        fs::read(self.path.join(SCENE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|scene| crate::gemini::validate_cached_scene(&scene).is_ok())
    }

    /// Return whether the scene and picture are both usable in this revision.
    pub(crate) fn visual_complete(&self) -> bool {
        self.path.join(ILLUSTRATION_FILE).is_file() && self.scene_valid()
    }

    /// Return whether this current revision can still reuse a previous pair.
    pub(crate) fn accepts_previous_visual(&self) -> bool {
        !self.exists(PREVIOUS_VISUAL_RETIRED_FILE)
    }

    /// Disable previous visual reuse after an explicit reroll or metadata replacement.
    /// The caller holds the current visual lease before changing any artifacts.
    pub(crate) fn retire_previous_visual(&self) -> Result<()> {
        let path = self.filepath(PREVIOUS_VISUAL_RETIRED_FILE)?;
        File::create(path).map_err(StateFailure::new)?;
        Ok(())
    }

    /// Return whether one cached filename already exists.
    pub fn exists(&self, filename: &str) -> bool {
        self.path.join(filename).exists()
    }

    /// Return the absolute path for one cached filename.
    pub fn filepath(&self, filename: &str) -> Result<PathBuf> {
        fs::create_dir_all(&self.path).map_err(StateFailure::new)?;
        Ok(self.path.join(filename))
    }

    /// Return one staged temporary file path.
    pub fn stage(&self, suffix: &str) -> Result<PathBuf> {
        fs::create_dir_all(&self.path).map_err(StateFailure::new)?;
        let file = Builder::new()
            .suffix(suffix)
            .tempfile_in(&self.path)
            .map_err(StateFailure::new)?;
        let (_handle, path) = file.keep().map_err(StateFailure::new)?;
        Ok(path)
    }

    /// Atomically replace the final filename with the staged file.
    pub fn commit(&self, staged: &Path, filename: &str) -> Result<()> {
        fs::create_dir_all(&self.path).map_err(StateFailure::new)?;
        if let CommitPlan::Failing { count, index } = &self.plan {
            let current = *count.borrow();
            *count.borrow_mut() += 1;
            if current == *index {
                return Err(StateFailure::new(anyhow!("commit failed")).into());
            }
        }
        fs::rename(staged, self.path.join(filename)).map_err(StateFailure::new)?;
        Ok(())
    }

    /// Hold this visual revision's exclusive producer lock until the guard drops.
    pub fn hold_visual(&self, timeout: Duration) -> Result<VisualGuard> {
        Ok(VisualGuard {
            _file: self.hold(VISUAL_LOCK_FILE, timeout, "visual cache")?,
        })
    }

    /// Hold one root artifact stage's producer lease until the guard drops.
    pub(crate) fn hold_root_stage(
        &self,
        stage: RootStage,
        timeout: Duration,
    ) -> Result<RootStageGuard> {
        Ok(RootStageGuard {
            _file: self.hold(stage.filename(), timeout, "card stage")?,
        })
    }

    /// Resolve one root-stage lock path for cross-process race tests.
    #[cfg(test)]
    pub(crate) fn root_stage_lock_path(&self, stage: RootStage) -> PathBuf {
        self.lock_path(stage.filename())
    }

    fn hold(&self, filename: &str, timeout: Duration, label: &str) -> Result<File> {
        let path = self.lock_path(filename);
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("cache lock path has no parent"))?;
        fs::create_dir_all(parent).map_err(StateFailure::new)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(StateFailure::new)?;
        let started = Instant::now();
        loop {
            if try_exclusive_lock(&file)? {
                return Ok(file);
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                bail!(
                    "{label} remained locked for {} ms at '{}'",
                    timeout.as_millis(),
                    path.display()
                );
            }
            sleep(LOCK_POLL.min(timeout.saturating_sub(elapsed)));
        }
    }

    fn lock_path(&self, filename: &str) -> PathBuf {
        let identity = self.path.strip_prefix(&self.root).unwrap_or(&self.path);
        let digest = format!(
            "{:x}",
            md5::compute(identity.as_os_str().as_encoded_bytes())
        );
        self.root.join(LOCK_DIRECTORY).join(digest).join(filename)
    }
}

/// Acquire visual leases in path order, with duplicate caches locked once.
pub(crate) fn hold_visuals(mut visuals: Vec<Cache>, timeout: Duration) -> Result<Vec<VisualGuard>> {
    visuals.sort_by_key(Cache::path);
    visuals.dedup_by(|left, right| left.path == right.path);
    visuals
        .iter()
        .map(|visual| visual.hold_visual(timeout))
        .collect()
}

#[cfg(unix)]
fn try_exclusive_lock(file: &File) -> Result<bool> {
    use rustix::fs::{FlockOperation, flock};
    match flock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(error)
            if error == rustix::io::Errno::WOULDBLOCK || error == rustix::io::Errno::AGAIN =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn try_exclusive_lock(file: &File) -> Result<bool> {
    classify_lock(file.try_lock())
}

#[cfg(any(test, not(unix)))]
fn classify_lock(result: std::result::Result<(), std::fs::TryLockError>) -> Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::classify_lock;

    #[test]
    fn contended_standard_lock_is_not_an_operational_failure() {
        let result = classify_lock(Err(std::fs::TryLockError::WouldBlock));
        assert!(
            !result.expect("contended lock must remain a retryable state"),
            "contended lock became an operational failure"
        );
    }

    #[test]
    fn standard_lock_io_error_stays_an_operational_failure() {
        let result = classify_lock(Err(std::fs::TryLockError::Error(std::io::Error::other(
            "broken lock",
        ))));
        assert!(
            result.is_err(),
            "standard lock I/O failure was mistaken for contention"
        );
    }
}
