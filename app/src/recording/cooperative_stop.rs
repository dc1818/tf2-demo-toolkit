use super::{fs, Mutex, OpenOptions, Path, PathBuf, Result, Write};
use anyhow::{ensure, Context};

const REQUEST: &str = "STOP_AFTER_CLIP.txt";
const QUIT: &[u8] = b"echo TF2_TOOLKIT_STOP_AFTER_CLIP; quit\n";
static ACTIVE: Mutex<Option<Batch>> = Mutex::new(None);

struct Batch {
    session: PathBuf,
    installed: PathBuf,
    starts: Vec<String>,
    armed: bool,
}

pub(super) struct Registration;

impl Drop for Registration {
    fn drop(&mut self) {
        *ACTIVE.lock() = None;
    }
}

pub(super) fn register(
    session: &Path,
    installed: PathBuf,
    starts: Vec<String>,
) -> Result<Registration> {
    let mut active = ACTIVE.lock();
    ensure!(active.is_none(), "a recording batch is already active");
    *active = Some(Batch {
        session: session.into(),
        installed,
        starts,
        armed: false,
    });
    Ok(Registration)
}

pub(super) fn requested(session: &Path) -> bool {
    session.join(REQUEST).is_file()
}

/// Keep the active capture's original end and flush commands. The next
/// not-yet-loaded VDM start exits TF2 instead of opening another writer.
pub fn request_batch_stop() -> Result<bool> {
    ACTIVE
        .lock()
        .as_mut()
        .context("no active recording batch")?
        .request()
}

impl Batch {
    fn request(&mut self) -> Result<bool> {
        if self.armed {
            return Ok(false);
        }
        if !requested(&self.session) {
            let mut latch = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.session.join(REQUEST))?;
            latch.write_all(b"Stop requested. Unconfirmed captures require manual review. Automatic retry is disabled.\n")?;
            latch.sync_all()?;
        }
        let mut first_error = None;
        for name in &self.starts {
            if let Err(error) = self.replace_start(name) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(err) = first_error {
            return Err(err).context("some recording starts could not be disabled. Retry stop");
        }
        self.armed = true;
        Ok(true)
    }

    fn replace_start(&self, name: &str) -> Result<()> {
        ensure!(
            Path::new(name).file_name().is_some_and(|n| n == name) && name.ends_with("_start.cfg"),
            "invalid batch start name"
        );
        let target = self.installed.join(name);
        ensure!(
            fs::symlink_metadata(&target)?.is_file(),
            "start command is no longer a file"
        );
        let bytes = fs::read(&target)?;
        if bytes == QUIT {
            return Ok(());
        }
        ensure!(
            bytes == fs::read(self.session.join("batch_cfg").join(name))?,
            "batch start command was modified externally"
        );
        let temp = target.with_extension("stop.tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let result = (|| -> Result<()> {
            file.write_all(QUIT)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_replace_owned_starts_and_keep_interrupted_media_out_of_recovery() {
        let root = std::env::temp_dir().join(format!(
            "toolkit-stop-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let installed = root.join("installed");
        let source = root.join("batch_cfg");
        fs::create_dir_all(&installed).unwrap();
        fs::create_dir_all(&source).unwrap();
        for dir in [&source, &installed] {
            fs::write(dir.join("one_start.cfg"), "begin").unwrap();
            fs::write(dir.join("two_start.cfg"), "begin").unwrap();
            fs::write(dir.join("one_stop.cfg"), "end").unwrap();
        }
        let mut batch = Batch {
            session: root.clone(),
            installed: installed.clone(),
            starts: vec!["one_start.cfg".into(), "two_start.cfg".into()],
            armed: false,
        };
        fs::write(installed.join("one_start.cfg"), "edited").unwrap();
        assert!(batch.request().is_err());
        assert!(super::super::automatic_recovery_disabled(&root));
        assert_eq!(
            fs::read(installed.join("one_start.cfg")).unwrap(),
            b"edited"
        );
        assert_eq!(fs::read(installed.join("two_start.cfg")).unwrap(), QUIT);
        fs::write(installed.join("one_start.cfg"), "begin").unwrap();
        assert!(batch.request().unwrap());
        assert!(!batch.request().unwrap());
        assert_eq!(fs::read(installed.join("one_stop.cfg")).unwrap(), b"end");
        assert_eq!(fs::read(source.join("one_start.cfg")).unwrap(), b"begin");
        assert!(batch.replace_start("../one_start.cfg").is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
