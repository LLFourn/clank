//! Where the remote token is kept: never in the user config, which
//! agents and transcripts read as a matter of course.
//!
//! A store is reached only from inside [`crate::door::Door`]'s hold of
//! `~/.clank/remote.lock`; nothing here locks.

use std::path::{Path, PathBuf};

/// The token's backing store.
///
/// An error never carries the token: the door masks what a store
/// says before it reaches anyone, but a store must not count on it.
pub trait Secrets: Send + Sync {
    /// The stored token, or `None` when none was ever stored. A store
    /// that is there but cannot be read is an error, never `None`.
    fn read(&self) -> anyhow::Result<Option<String>>;
    /// Store `token`, replacing any held.
    fn write(&self, token: &str) -> anyhow::Result<()>;
    /// The store in words an operator can act on.
    fn describe(&self) -> String;
}

/// This user's store for `home`: `~/.clank/remote-token` on every
/// platform. The macOS keychain is not used: against processes running
/// as the same user it was no boundary, and a read by a newly built
/// clank waited on a prompt (remote-keychain-hang).
pub fn platform(home: &Path) -> std::sync::Arc<dyn Secrets> {
    std::sync::Arc::new(TokenFile::at(home))
}

/// One name for a home however it is spelled — `/Users/x`,
/// `/Users/x/.`, a symlink to it — so every spelling that shares its
/// `remote.lock` and sessions also shares its token.
fn identity(home: &Path) -> PathBuf {
    std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf())
}

const TOKEN_FILE: &str = ".clank/remote-token";

/// `~/.clank/remote-token`: every file it writes is created
/// `O_CREAT|O_EXCL` with mode 0600, so the token is never readable by
/// others for an instant, and is never chmodded after. Against a
/// process running as the user it is no protection at all.
pub struct TokenFile {
    path: PathBuf,
}

impl TokenFile {
    pub fn at(home: &Path) -> Self {
        Self {
            path: identity(home).join(TOKEN_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Secrets for TokenFile {
    fn read(&self) -> anyhow::Result<Option<String>> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let mut file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => anyhow::bail!("opening `{}`: {e}", self.path.display()),
        };
        let meta = file.metadata()?;
        anyhow::ensure!(
            meta.is_file(),
            "`{}` is not a regular file",
            self.path.display()
        );
        let mode = meta.mode() & 0o777;
        anyhow::ensure!(
            mode & 0o077 == 0,
            "`{}` is readable by others (mode {mode:o}); the remote stays off until \
             `chmod 600 {}`",
            self.path.display(),
            self.path.display()
        );
        let mut token = String::new();
        file.read_to_string(&mut token)
            .map_err(|e| anyhow::anyhow!("reading `{}`: {e}", self.path.display()))?;
        let token = token.trim_end_matches('\n');
        // An empty file is not an absent one: absent mints a new token
        // and ends every session, which a truncated write must not do.
        anyhow::ensure!(
            !token.is_empty(),
            "`{}` holds no token; the remote stays off until it is removed or fixed",
            self.path.display()
        );
        Ok(Some(token.to_string()))
    }

    fn write(&self, token: &str) -> anyhow::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let dir = self
            .path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("no parent for `{}`", self.path.display()))?;
        std::fs::create_dir_all(dir)?;
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix).expect("the OS random source answers");
        let tmp = dir.join(format!(
            ".remote-token.{}.tmp",
            suffix
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        let written = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)?;
            file.write_all(token.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!("writing `{}`: {e}", self.path.display());
        }
        Ok(())
    }

    fn describe(&self) -> String {
        format!("`{}`", self.path.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const TOKEN: &str = "PLACEHOLDER-TOKEN-NOT-REAL";

    #[test]
    fn the_token_file_is_created_0600_and_a_looser_one_is_refused_until_fixed() {
        let home = tempfile::tempdir().unwrap();
        let file = TokenFile::at(home.path());
        assert_eq!(file.read().unwrap(), None);
        file.write(TOKEN).unwrap();
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "created owner-only, not chmodded after");
        assert_eq!(file.read().unwrap().as_deref(), Some(TOKEN));
        file.write("PLACEHOLDER-SECOND").unwrap();
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a replacement is created owner-only too");

        std::fs::remove_file(file.path()).unwrap();
        std::fs::write(file.path(), TOKEN).unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = file.read().expect_err("a world-readable token is refused");
        assert!(format!("{err:#}").contains("chmod 600"), "{err:#}");
        assert!(!format!("{err:#}").contains(TOKEN));
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            file.read().unwrap().as_deref(),
            Some(TOKEN),
            "fixed, it reads"
        );
    }

    #[test]
    fn an_empty_token_file_is_an_error_not_an_absent_token() {
        let home = tempfile::tempdir().unwrap();
        let file = TokenFile::at(home.path());
        std::fs::create_dir_all(file.path().parent().unwrap()).unwrap();
        std::fs::write(file.path(), "\n").unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(file.read().is_err());
    }

    /// The default store, macOS included, is the file the door's
    /// tests use: there is no second backend for a build to pick.
    #[test]
    fn the_platform_store_is_the_token_file() {
        let home = tempfile::tempdir().unwrap();
        platform(home.path()).write(TOKEN).unwrap();
        assert_eq!(
            TokenFile::at(home.path()).read().unwrap().as_deref(),
            Some(TOKEN)
        );
    }

    #[test]
    fn a_symlinked_token_file_is_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let file = TokenFile::at(home.path());
        std::fs::create_dir_all(file.path().parent().unwrap()).unwrap();
        let elsewhere = home.path().join("elsewhere");
        std::fs::write(&elsewhere, TOKEN).unwrap();
        std::os::unix::fs::symlink(&elsewhere, file.path()).unwrap();
        assert!(file.read().is_err());
    }
}
