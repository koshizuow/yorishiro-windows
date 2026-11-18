//! The NVIDIA high performance mode's driver profile from the command line (src/nvprofile.rs), for tests. Windows only.
//!   nv_profile status <exe name>      whether the profile is there and what it sets
//!   nv_profile enable <exe name>      make it (profile "Yorishiro: <exe>", power mode prefer maximum)
//!   nv_profile disable <exe name>     delete it again
#[cfg(not(windows))]
fn main() {
    eprintln!("nv_profile is Windows only");
}

#[cfg(windows)]
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (cmd, exe) = (a.get(1).map(String::as_str).unwrap_or("status"), a.get(2).cloned().unwrap_or_else(|| "track_camera.exe".into()));
    let r = match cmd {
        "status" => yorishiro_spout_gd::nvprofile::status(&exe),
        "enable" => yorishiro_spout_gd::nvprofile::enable(&exe),
        "disable" => yorishiro_spout_gd::nvprofile::disable(&exe),
        _ => Err("status, enable or disable".into()),
    };
    match r {
        Ok(s) => println!("{s}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

