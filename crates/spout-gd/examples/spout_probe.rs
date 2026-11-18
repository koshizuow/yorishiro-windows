//! spout_probe [NAME [OUT.pam]]: lists the Spout senders, opens NAME (default: the active sender) the way a receiver
//! does and saves one frame as a PAM image (RGB_ALPHA, readable by Pillow and netpbm), to check the size, colours and
//! alpha that receivers get. Windows only.

#[cfg(not(windows))]
fn main() {
    eprintln!("spout_probe needs Windows");
}

#[cfg(windows)]
fn main() {
    use std::io::Write;
    use windows::core::{Interface, PCSTR};
    use windows::Win32::Foundation::{HANDLE, HMODULE};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingA, FILE_MAP_READ};

    fn read_map(name: &str, size: usize) -> Option<Vec<u8>> {
        let cname = format!("{name}\0");
        unsafe {
            let h = OpenFileMappingA(FILE_MAP_READ.0, false, PCSTR(cname.as_ptr())).ok()?;
            let v = MapViewOfFile(h, FILE_MAP_READ, 0, 0, size);
            if v.Value.is_null() {
                return None;
            }
            Some(std::slice::from_raw_parts(v.Value as *const u8, size).to_vec())
        }
    }
    let names: Vec<String> = read_map("SpoutSenderNames", 64 * 256)
        .map(|b| {
            b.chunks(256)
                .map(|s| String::from_utf8_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(256)]).into_owned())
                .take_while(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    println!("senders: {names:?}");
    let active = read_map("ActiveSenderName", 256)
        .map(|s| String::from_utf8_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(256)]).into_owned())
        .unwrap_or_default();
    println!("active: {active:?}");
    let args: Vec<String> = std::env::args().collect();
    let name = args.get(1).cloned().unwrap_or(active);
    let Some(info) = read_map(&name, 280) else {
        println!("no sender {name:?}");
        std::process::exit(1);
    };
    let u = |i: usize| u32::from_le_bytes(info[i..i + 4].try_into().unwrap());
    let (handle, w, h, format) = (u(0), u(4), u(8), u(12));
    let desc: String = String::from_utf16_lossy(
        &info[20..276].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect::<Vec<_>>(),
    );
    println!("{name}: handle {handle:#x}, {w}x{h}, DXGI format {format}, description {desc:?}");
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]), D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).unwrap();
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
        let mut shared: Option<ID3D11Texture2D> = None;
        dev.OpenSharedResource(HANDLE(handle as usize as *mut _), &mut shared).expect("opening the shared texture");
        let shared = shared.unwrap();
        let mut d = D3D11_TEXTURE2D_DESC::default();
        shared.GetDesc(&mut d);
        println!("opened: {}x{}, format {}", d.Width, d.Height, d.Format.0);
        d.Usage = D3D11_USAGE_STAGING;
        d.BindFlags = 0;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        d.MiscFlags = 0;
        let mut staging: Option<ID3D11Texture2D> = None;
        dev.CreateTexture2D(&d, None, Some(&mut staging)).unwrap();
        let staging = staging.unwrap();
        ctx.CopyResource(&staging, &shared);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
        let out = args.get(2).cloned().unwrap_or("spout_probe.pam".into());
        let mut f = std::fs::File::create(&out).unwrap();
        write!(f, "P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n", d.Width, d.Height).unwrap();
        let bgra = d.Format.0 == 87;
        for y in 0..d.Height as usize {
            let row = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), d.Width as usize * 4);
            if bgra {
                let swapped: Vec<u8> = row.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
                f.write_all(&swapped).unwrap();
            } else {
                f.write_all(row).unwrap();
            }
        }
        ctx.Unmap(&staging, 0);
        let _ = shared.cast::<ID3D11Resource>();
        println!("saved {out}");
    }
}
