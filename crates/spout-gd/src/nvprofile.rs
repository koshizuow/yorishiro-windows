//! "NVIDIA high performance mode": an NVIDIA driver profile for the app's exe that keeps the GPU's clocks up while
//! it runs (the Control Panel's "Power management mode: Prefer maximum performance"), written with NVAPI's driver
//! settings (DRS) functions from nvapi64.dll, which ships with the driver. Measured on an RTX 3080 Ti laptop
//! (2026-11-18): the GPU stayed at about 300 MHz under the tracker's light load and the landmark stage took 19.5 ms;
//! with the profile 1125 MHz and 7.7 ms, for about 8 W more. Writing the profile needs no administrator.
#![allow(dead_code)]
use std::ffi::c_void;
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type Status = i32;
type Session = *mut c_void;
type Profile = *mut c_void;
const OK: Status = 0;
const PROFILE_NOT_FOUND: Status = -163;

/// NvAPI_UnicodeString
type UStr = [u16; 2048];

/// "Power management mode", and its "prefer maximum performance" value
const PREFERRED_PSTATE_ID: u32 = 0x1057EB71;
const PREFERRED_PSTATE_PREFER_MAX: u32 = 1;

#[repr(C)]
struct ProfileV1 {
    version: u32,
    name: UStr,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[repr(C)]
struct ApplicationV1 {
    version: u32,
    is_predefined: u32,
    app_name: UStr,
    friendly_name: UStr,
    launcher: UStr,
}

/// the value union: a DWORD, binary (length + 4096 bytes) or a string
#[repr(C)]
struct Value {
    data: [u32; 1025],
}

#[repr(C)]
struct SettingV1 {
    version: u32,
    name: UStr,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: Value,
    current: Value,
}

fn version<T>(v: u32) -> u32 {
    std::mem::size_of::<T>() as u32 | (v << 16)
}

fn ustr(s: &str) -> Box<UStr> {
    let mut b = Box::new([0u16; 2048]);
    for (i, c) in s.encode_utf16().take(2047).enumerate() {
        b[i] = c;
    }
    b
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: the NVAPI structs are plain integers and arrays, all zero is valid
    unsafe { Box::new(std::mem::zeroed()) }
}

struct Api {
    qi: unsafe extern "C" fn(u32) -> *const c_void,
}

impl Api {
    fn load() -> Result<Api, String> {
        unsafe {
            let name: Vec<u16> = "nvapi64.dll".encode_utf16().chain(Some(0)).collect();
            let lib = LoadLibraryW(PCWSTR(name.as_ptr())).map_err(|_| "no NVIDIA driver (nvapi64.dll)".to_string())?;
            let qi = GetProcAddress(lib, PCSTR(c"nvapi_QueryInterface".as_ptr() as *const u8)).ok_or("nvapi_QueryInterface missing")?;
            let api = Api { qi: std::mem::transmute(qi) };
            let init: unsafe extern "C" fn() -> Status = api.f(0x0150E828)?;
            check(init(), "NvAPI_Initialize")?;
            Ok(api)
        }
    }

    unsafe fn f<F: Copy>(&self, id: u32) -> Result<F, String> {
        let p = unsafe { (self.qi)(id) };
        if p.is_null() {
            return Err(format!("NVAPI function {id:#x} missing"));
        }
        Ok(unsafe { std::mem::transmute_copy(&p) })
    }
}

fn check(s: Status, what: &str) -> Result<(), String> {
    if s == OK { Ok(()) } else { Err(format!("{what}: NVAPI status {s}")) }
}

/// A loaded settings session, destroyed when dropped
struct Drs {
    api: Api,
    h: Session,
}

impl Drs {
    fn open() -> Result<Drs, String> {
        let api = Api::load()?;
        let mut h: Session = std::ptr::null_mut();
        unsafe {
            let create: unsafe extern "C" fn(*mut Session) -> Status = api.f(0x0694D52E)?;
            check(create(&mut h), "DRS_CreateSession")?;
            let load: unsafe extern "C" fn(Session) -> Status = api.f(0x375DBD6B)?;
            let d = Drs { api, h };
            check(load(h), "DRS_LoadSettings")?;
            Ok(d)
        }
    }

    fn find(&self, name: &str) -> Result<Option<Profile>, String> {
        let n = ustr(name);
        let mut p: Profile = std::ptr::null_mut();
        unsafe {
            let find: unsafe extern "C" fn(Session, *const u16, *mut Profile) -> Status = self.api.f(0x7E4A9A0B)?;
            match find(self.h, n.as_ptr(), &mut p) {
                OK => Ok(Some(p)),
                PROFILE_NOT_FOUND => Ok(None),
                s => Err(format!("DRS_FindProfileByName: NVAPI status {s}")),
            }
        }
    }

    fn save(&self) -> Result<(), String> {
        unsafe {
            let save: unsafe extern "C" fn(Session) -> Status = self.api.f(0xFCBC7E14)?;
            check(save(self.h), "DRS_SaveSettings")
        }
    }

    fn power_setting(&self, p: Profile) -> Result<Option<u32>, String> {
        let mut s = zeroed::<SettingV1>();
        s.version = version::<SettingV1>(1);
        unsafe {
            let get: unsafe extern "C" fn(Session, Profile, u32, *mut SettingV1) -> Status = self.api.f(0x73BF8338)?;
            match get(self.h, p, PREFERRED_PSTATE_ID, &mut *s) {
                OK => Ok(Some(s.current.data[0])),
                -160 => Ok(None), // NVAPI_SETTING_NOT_FOUND
                st => Err(format!("DRS_GetSetting: NVAPI status {st}")),
            }
        }
    }
}

impl Drop for Drs {
    fn drop(&mut self) {
        unsafe {
            if let Ok(destroy) = self.api.f::<unsafe extern "C" fn(Session) -> Status>(0xDAD9CFF8) {
                destroy(self.h);
            }
        }
    }
}

fn profile_name(exe: &str) -> String {
    format!("Yorishiro: {exe}")
}

/// The NVIDIA driver is there (NVAPI loads and initializes)
pub fn available() -> bool {
    Api::load().is_ok()
}

/// Whether this exe's profile asks for maximum performance
pub fn is_enabled(exe: &str) -> Result<bool, String> {
    let d = Drs::open()?;
    match d.find(&profile_name(exe))? {
        None => Ok(false),
        Some(p) => Ok(d.power_setting(p)? == Some(PREFERRED_PSTATE_PREFER_MAX)),
    }
}

pub fn status(exe: &str) -> Result<String, String> {
    let d = Drs::open()?;
    match d.find(&profile_name(exe))? {
        None => Ok(format!("no profile \"{}\"", profile_name(exe))),
        Some(p) => Ok(format!("profile \"{}\": power management mode {:?} (1 = prefer maximum performance)", profile_name(exe), d.power_setting(p)?)),
    }
}

pub fn enable(exe: &str) -> Result<String, String> {
    let d = Drs::open()?;
    let p = match d.find(&profile_name(exe))? {
        Some(p) => p,
        None => unsafe {
            let mut pr = zeroed::<ProfileV1>();
            pr.version = version::<ProfileV1>(1);
            pr.name = *ustr(&profile_name(exe));
            let mut p: Profile = std::ptr::null_mut();
            let create: unsafe extern "C" fn(Session, *mut ProfileV1, *mut Profile) -> Status = d.api.f(0xCC176068)?;
            check(create(d.h, &mut *pr, &mut p), "DRS_CreateProfile")?;
            let mut app = zeroed::<ApplicationV1>();
            app.version = version::<ApplicationV1>(1);
            app.app_name = *ustr(&exe.to_lowercase());
            app.friendly_name = *ustr(exe);
            let add: unsafe extern "C" fn(Session, Profile, *mut ApplicationV1) -> Status = d.api.f(0x4347A9DE)?;
            check(add(d.h, p, &mut *app), "DRS_CreateApplication")?;
            p
        },
    };
    let mut s = zeroed::<SettingV1>();
    s.version = version::<SettingV1>(1);
    s.id = PREFERRED_PSTATE_ID;
    s.kind = 0; // NVDRS_DWORD_TYPE
    s.current.data[0] = PREFERRED_PSTATE_PREFER_MAX;
    unsafe {
        let set: unsafe extern "C" fn(Session, Profile, *mut SettingV1) -> Status = d.api.f(0x577DD202)?;
        check(set(d.h, p, &mut *s), "DRS_SetSetting")?;
    }
    d.save()?;
    Ok(format!("profile \"{}\" saved: prefer maximum performance for {exe}", profile_name(exe)))
}

pub fn disable(exe: &str) -> Result<String, String> {
    let d = Drs::open()?;
    let Some(p) = d.find(&profile_name(exe))? else { return Ok("there was no profile".into()) };
    unsafe {
        let del: unsafe extern "C" fn(Session, Profile) -> Status = d.api.f(0x17093206)?;
        check(del(d.h, p), "DRS_DeleteProfile")?;
    }
    d.save()?;
    Ok(format!("profile \"{}\" deleted", profile_name(exe)))
}
