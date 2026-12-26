//! Paths an in-process embedder (the Python or Node SDK) bundles for the engine: the signed
//! `smol-vmm` boot helper, the directory holding libkrun and libkrunfw, and the guest agent
//! rootfs tarball. An embedder hands them over once with [`set_bundle`]; the engine consults
//! them before the `SMOLVM_BOOT_BINARY`, `SMOLVM_LIB_DIR` and `SMOLVM_AGENT_ROOTFS_TAR`
//! environment variables, which remain the CLI-facing overrides.
//!
//! Disk templates (`storage-template.ext4[.zst]`, `overlay-template.ext4[.zst]`) are found
//! beside the agent rootfs tarball: [`set_bundle`] registers that directory as a template root.
//!
//! They are kept out of the process environment on purpose. When an SDK exported them as
//! environment variables, every `smolvm` CLI the embedding program spawned inherited them, so a
//! branch made from a Python script booted with the SDK's helper, which arms a parent-death
//! watchdog and exits as soon as the CLI that spawned it returns. The machine died within
//! seconds, and the SDK's bundled libraries and agent rootfs shadowed the CLI's own.
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

/// What an embedder bundles. Every field is optional: a missing one falls back to the
/// environment variable and then to the engine's own layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bundle {
    /// A `_boot-vm`-capable helper to spawn instead of `current_exe`.
    pub boot_binary: Option<PathBuf>,
    /// Directory holding libkrun and libkrunfw.
    pub lib_dir: Option<PathBuf>,
    /// Guest agent rootfs as a tarball, extracted on first use.
    pub agent_rootfs_tar: Option<PathBuf>,
}

static BUNDLE: OnceLock<Bundle> = OnceLock::new();

/// The directory of the smolvm crate that was compiled into this binary, as
/// it was on the build machine. Embedders use it to find the sources of this
/// exact build for guard tests (BuffaloX scans `src/agent/manager.rs` to pin
/// the boot-child argv it must recognise) and the bundled `lib/` next to the
/// crate, which works for a `path` dependency and a `git` one alike (cargo
/// checks the latter out under `~/.cargo/git/checkouts/`).
pub const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn embed_slot(slot: &RwLock<Option<PathBuf>>) -> Option<PathBuf> {
    slot.read().unwrap_or_else(|err| err.into_inner()).clone()
}

fn set_embed_slot(slot: &RwLock<Option<PathBuf>>, path: PathBuf) {
    *slot.write().unwrap_or_else(|err| err.into_inner()) = Some(path);
}

fn clear_embed_slot(slot: &RwLock<Option<PathBuf>>) {
    *slot.write().unwrap_or_else(|err| err.into_inner()) = None;
}

static EMBED_DATA_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static EMBED_AGENT_ROOTFS: RwLock<Option<PathBuf>> = RwLock::new(None);
static EMBED_LIB_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// In-process data dir. Checked before `SMOLVM_DATA_DIR` so an embedder does not
/// have to call `setenv` after other threads are running.
pub fn set_data_dir(path: impl Into<PathBuf>) {
    set_embed_slot(&EMBED_DATA_DIR, path.into());
}

/// Embedder override, else `SMOLVM_DATA_DIR`.
pub fn data_dir() -> Option<PathBuf> {
    embed_slot(&EMBED_DATA_DIR).or_else(|| env_path("SMOLVM_DATA_DIR"))
}

/// In-process agent rootfs directory. Checked before `SMOLVM_AGENT_ROOTFS`.
pub fn set_agent_rootfs(path: impl Into<PathBuf>) {
    set_embed_slot(&EMBED_AGENT_ROOTFS, path.into());
}

/// Embedder override, else `SMOLVM_AGENT_ROOTFS`.
pub fn agent_rootfs() -> Option<PathBuf> {
    embed_slot(&EMBED_AGENT_ROOTFS).or_else(|| env_path("SMOLVM_AGENT_ROOTFS"))
}

/// In-process libkrun directory. Checked before the bundle and `SMOLVM_LIB_DIR`.
pub fn set_lib_dir(path: impl Into<PathBuf>) {
    set_embed_slot(&EMBED_LIB_DIR, path.into());
}

/// Drop in-process path overrides. Tests use this so one case does not leak
/// into the next. Runtime callers keep the values for the process lifetime.
pub fn clear_embed_paths() {
    clear_embed_slot(&EMBED_DATA_DIR);
    clear_embed_slot(&EMBED_AGENT_ROOTFS);
    clear_embed_slot(&EMBED_LIB_DIR);
}

/// Record the embedder's bundle for this process. The first call wins; a later call with a
/// different bundle returns it as the error so the caller can report the conflict.
pub fn set_bundle(bundle: Bundle) -> Result<(), Bundle> {
    match BUNDLE.set(bundle.clone()) {
        Ok(()) => {
            // An SDK ships its disk templates beside the rootfs tarball.
            if let Some(dir) = bundle
                .agent_rootfs_tar
                .as_deref()
                .and_then(std::path::Path::parent)
            {
                smolvm_pack::assets::add_template_root(dir.to_path_buf());
            }
            Ok(())
        }
        Err(_) if BUNDLE.get() == Some(&bundle) => Ok(()),
        Err(rejected) => Err(rejected),
    }
}

/// The bundle an embedder registered, if any.
pub fn bundle() -> Option<&'static Bundle> {
    BUNDLE.get()
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The boot helper to spawn: the embedder's, else `SMOLVM_BOOT_BINARY`, else none (spawn self).
pub fn boot_binary() -> Option<PathBuf> {
    bundle()
        .and_then(|b| b.boot_binary.clone())
        .or_else(|| env_path("SMOLVM_BOOT_BINARY"))
}

/// Where libkrun and libkrunfw live: the embedder's directory, else `SMOLVM_LIB_DIR`.
pub fn lib_dir() -> Option<PathBuf> {
    embed_slot(&EMBED_LIB_DIR)
        .or_else(|| bundle().and_then(|b| b.lib_dir.clone()))
        .or_else(|| env_path(crate::data::consts::ENV_SMOLVM_LIB_DIR))
}

/// The guest agent rootfs tarball: the embedder's, else `SMOLVM_AGENT_ROOTFS_TAR`.
pub fn agent_rootfs_tar() -> Option<PathBuf> {
    bundle()
        .and_then(|b| b.agent_rootfs_tar.clone())
        .or_else(|| env_path("SMOLVM_AGENT_ROOTFS_TAR"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_identical_bundle_is_accepted_and_a_different_one_is_refused() {
        let b = Bundle {
            boot_binary: Some(PathBuf::from("/pkg/smol-vmm")),
            lib_dir: Some(PathBuf::from("/pkg")),
            agent_rootfs_tar: None,
        };
        // Whatever another test registered first, registering the same thing twice must be fine
        // and registering something else must be refused rather than silently ignored.
        let first = set_bundle(b.clone());
        let again = set_bundle(b.clone());
        assert_eq!(first.is_ok(), again.is_ok());
        let other = Bundle {
            boot_binary: Some(PathBuf::from("/elsewhere")),
            ..Default::default()
        };
        assert!(set_bundle(other.clone()).is_err() || bundle() == Some(&other));
    }

    /// The slots are process-global and other tests resolve paths through them
    /// (`default_path`, `vm_cache_root`) on their own threads, so this test
    /// only reads: with no slot set, every lookup falls back to the environment
    /// and never to a stale value. The `set_*` → lookup wiring is covered by
    /// `agent::manager::tests::vm_cache_root_follows_the_embedder_data_dir`.
    #[test]
    fn unset_slots_fall_back_to_the_environment() {
        assert_eq!(
            data_dir(),
            env_path("SMOLVM_DATA_DIR"),
            "a slot must not be left set by an earlier test"
        );
        assert_eq!(
            agent_rootfs(),
            env_path("SMOLVM_AGENT_ROOTFS"),
            "a slot must not be left set by an earlier test"
        );
        assert_eq!(lib_dir().is_none() || bundle().is_some(), true);
    }
}
