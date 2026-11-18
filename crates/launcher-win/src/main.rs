//! Yorishiro.exe, the Windows launcher (what run.sh and the AppImage's AppRun do on Linux): picks which copy of the
//! app this is and starts the app (yorishiro-app.exe beside it) with that copy's settings folder.
//!
//! - `--instance=N` asks for copy N. Without it a copy takes the lowest number no running copy holds (a lock file
//!   per number in %APPDATA%\yorishiro-instances), so opening the app twice works.
//! - Copy 1 uses %APPDATA%\yorishiro as usual. Copy N > 1 gets APPDATA=%APPDATA%\yorishiro-instances\N (Godot
//!   takes its user folder from APPDATA), and that folder's Live2DModels, Items and Backgrounds are directory
//!   junctions to copy 1's, so the libraries stay shared. Junctions need no administrator.
//! - YORISHIRO_INSTANCE=N tells the app its number (lib/instance.gd: window title, plugin port, Spout and camera
//!   names, the iPhone input's port).
//!
//! YORISHIRO_APP overrides the app's path (for example the Godot editor with `--path app` in a development tree).
#![windows_subsystem = "windows"]

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

const SHARED: [&str; 3] = ["Live2DModels", "Items", "Backgrounds"];

fn lock(dir: &Path, n: u32) -> Option<File> {
    let f = OpenOptions::new().create(true).write(true).truncate(false).open(dir.join(format!("{n}.lock"))).ok()?;
    f.try_lock().ok()?;
    Some(f)
}

fn junction(link: &Path, target: &Path) {
    if link.exists() {
        return;
    }
    let _ = std::fs::create_dir_all(target);
    let _ = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .creation_flags_hidden()
        .status();
}

trait Hidden {
    fn creation_flags_hidden(&mut self) -> &mut Self;
}

impl Hidden for Command {
    fn creation_flags_hidden(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            self.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        }
        #[cfg(not(windows))]
        self
    }
}

fn main() {
    let mut wanted = 0u32;
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| match a.strip_prefix("--instance=") {
            Some(n) => {
                wanted = n.parse().unwrap_or(0);
                false
            }
            None => true,
        })
        .collect();

    let appdata = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_else(|| ".".into()));
    let dir = appdata.join("yorishiro-instances");
    let _ = std::fs::create_dir_all(&dir);
    // the lock is held (the file kept open) until the app exits
    let (n, _held) = if wanted > 0 {
        (wanted, lock(&dir, wanted))
    } else {
        let mut n = 1;
        loop {
            if let Some(f) = lock(&dir, n) {
                break (n, Some(f));
            }
            n += 1;
            if n > 64 {
                break (1, None);
            }
        }
    };

    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
    let app = std::env::var_os("YORISHIRO_APP").map(PathBuf::from).unwrap_or_else(|| exe_dir.join("yorishiro-app.exe"));
    let mut cmd = Command::new(&app);
    cmd.args(&args).current_dir(&exe_dir);
    if n > 1 {
        let own = dir.join(n.to_string());
        let data = own.join("yorishiro");
        let _ = std::fs::create_dir_all(&data);
        for s in SHARED {
            junction(&data.join(s), &appdata.join("yorishiro").join(s));
        }
        cmd.env("APPDATA", &own).env("YORISHIRO_INSTANCE", n.to_string());
    }
    let code = match cmd.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("Yorishiro: could not start {}: {e}", app.display());
            1
        }
    };
    std::process::exit(code);
}
