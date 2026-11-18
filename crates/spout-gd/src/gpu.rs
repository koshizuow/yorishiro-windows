//! The Spout2 output without the CPU, when Godot renders with Direct3D 12 (--rendering-driver d3d12):
//!
//! 1. A texture in a shared D3D12 heap on Godot's device (RGBA8, as the stage), wrapped into Godot with
//!    RenderingDevice.texture_create_from_extension; the GDScript side copies the stage into it with texture_copy,
//!    so Godot does that copy's barriers itself.
//! 2. Once Godot has submitted the frame (RenderingServer.frame_post_draw), frame() signals a shared fence on
//!    Godot's queue, behind that work.
//! 3. A D3D11 device on the same adapter (found by LUID) opens the shared texture and the fence, waits for the fence
//!    on the GPU and draws the texture into the Spout sender's BGRA texture with a tiny shader (Spout receivers want
//!    BGRA; a copy cannot change the format). Nothing waits on the CPU.

use crate::win::Sender;
use std::ffi::c_void;
use windows::core::{s, Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_SRV_DIMENSION_TEXTURE2D};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

const SHADER: &str = r#"
Texture2D<float4> src : register(t0);
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
float4 ps(float4 p : SV_Position) : SV_Target {
    return src.Load(int3(p.xy, 0));
}
"#;

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let r = D3DCompile(SHADER.as_ptr() as *const c_void, SHADER.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut errors));
        if let Err(e) = r {
            let msg = errors
                .map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).into_owned())
                .unwrap_or_default();
            return Err(windows::core::Error::new(e.code(), msg));
        }
        let b = code.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

pub struct Gpu {
    pub sender: Sender,
    queue: ID3D12CommandQueue,
    dev12: ID3D12Device,
    /// the shared texture, its D3D11 view and Godot's handle to it (the ID3D12Resource pointer)
    shared12: ID3D12Resource,
    srv: ID3D11ShaderResourceView,
    rtv: ID3D11RenderTargetView,
    fence12: ID3D12Fence,
    fence11: ID3D11Fence,
    ctx4: ID3D11DeviceContext4,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    value: u64,
    pub width: u32,
    pub height: u32,
}

/// the D3D11 adapter that is Godot's D3D12 device's
unsafe fn adapter_of(dev12: &ID3D12Device) -> windows::core::Result<IDXGIAdapter> {
    let luid = dev12.GetAdapterLuid();
    let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
    factory.EnumAdapterByLuid(luid)
}

unsafe fn shared_resource(dev12: &ID3D12Device, width: u32, height: u32) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width as u64,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    dev12.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_SHARED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)?;
    Ok(r.unwrap())
}

/// share a D3D12 object with an NT handle (closed after D3D11 opened it)
unsafe fn handle_of(dev12: &ID3D12Device, obj: &impl Interface) -> windows::core::Result<HANDLE> {
    dev12.CreateSharedHandle(&obj.cast::<ID3D12DeviceChild>()?, None, GENERIC_ALL.0, PCWSTR::null())
}

impl Gpu {
    /// device and queue: Godot's (RenderingDevice.get_driver_resource), borrowed pointers
    pub fn new(name: &str, device: u64, queue: u64, width: u32, height: u32) -> windows::core::Result<Gpu> {
        unsafe {
            let dev12 = ID3D12Device::from_raw_borrowed(&(device as *mut c_void)).ok_or(windows::core::Error::empty())?.clone();
            let queue = ID3D12CommandQueue::from_raw_borrowed(&(queue as *mut c_void)).ok_or(windows::core::Error::empty())?.clone();
            let adapter = adapter_of(&dev12)?;
            let sender = Sender::new(name, width, height, Some(&adapter))?;
            let dev1: ID3D11Device1 = sender.dev.cast()?;
            let dev5: ID3D11Device5 = sender.dev.cast()?;
            let ctx4: ID3D11DeviceContext4 = sender.ctx.cast()?;

            let fence12: ID3D12Fence = dev12.CreateFence(0, D3D12_FENCE_FLAG_SHARED)?;
            let h = handle_of(&dev12, &fence12)?;
            let mut fence11: Option<ID3D11Fence> = None;
            let opened = dev5.OpenSharedFence(h, &mut fence11);
            let _ = CloseHandle(h);
            opened?;
            let fence11 = fence11.unwrap();

            let vsb = compile(s!("vs"), s!("vs_5_0"))?;
            let psb = compile(s!("ps"), s!("ps_5_0"))?;
            let mut vs: Option<ID3D11VertexShader> = None;
            let mut ps: Option<ID3D11PixelShader> = None;
            sender.dev.CreateVertexShader(&vsb, None, Some(&mut vs))?;
            sender.dev.CreatePixelShader(&psb, None, Some(&mut ps))?;

            let (shared12, srv) = Self::share(&dev12, &dev1, width, height)?;
            let rtv = Self::target(&sender)?;
            Ok(Gpu {
                sender,
                queue,
                dev12,
                shared12,
                srv,
                rtv,
                fence12,
                fence11,
                ctx4,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                value: 0,
                width,
                height,
            })
        }
    }

    unsafe fn share(dev12: &ID3D12Device, dev1: &ID3D11Device1, w: u32, h: u32) -> windows::core::Result<(ID3D12Resource, ID3D11ShaderResourceView)> {
        let shared12 = shared_resource(dev12, w, h)?;
        let hd = handle_of(dev12, &shared12)?;
        let tex11 = dev1.OpenSharedResource1::<ID3D11Texture2D>(hd);
        let _ = CloseHandle(hd);
        let tex11 = tex11?;
        let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        dev1.CreateShaderResourceView(&tex11, Some(&desc), Some(&mut srv))?;
        Ok((shared12, srv.unwrap()))
    }

    unsafe fn target(sender: &Sender) -> windows::core::Result<ID3D11RenderTargetView> {
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        sender.dev.CreateRenderTargetView(&sender.tex, None, Some(&mut rtv))?;
        Ok(rtv.unwrap())
    }

    /// the D3D12 texture Godot wraps (texture_create_from_extension takes the ID3D12Resource pointer)
    pub fn image(&self) -> u64 {
        self.shared12.as_raw() as u64
    }

    /// a new shared texture (and Spout texture) for a new stage size; Godot has to wrap image() again
    pub fn resize(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        unsafe {
            self.sender.resize(width, height)?;
            let dev1: ID3D11Device1 = self.sender.dev.cast()?;
            let (shared12, srv) = Self::share(&self.dev12, &dev1, width, height)?;
            self.shared12 = shared12;
            self.srv = srv;
            self.rtv = Self::target(&self.sender)?;
        }
        (self.width, self.height) = (width, height);
        Ok(())
    }

    /// After Godot submitted the frame whose commands copied the stage into image(): fence on Godot's queue, then
    /// the D3D11 side waits for it and converts into the Spout texture
    pub fn frame(&mut self) -> windows::core::Result<()> {
        self.value += 1;
        let v = self.value;
        unsafe {
            self.queue.Signal(&self.fence12, v)?;
            let ctx = &self.sender.ctx;
            self.ctx4.Wait(&self.fence11, v)?;
            let (rtv, srv, vs, ps, w, h) = (&self.rtv, &self.srv, &self.vs, &self.ps, self.width, self.height);
            self.sender.access.with(|| {
                ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
                ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                ctx.IASetInputLayout(None);
                ctx.VSSetShader(vs, None);
                ctx.PSSetShader(ps, None);
                ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                ctx.OMSetBlendState(None, None, 0xffff_ffff);
                ctx.Draw(3, 0);
                ctx.PSSetShaderResources(0, Some(&[None]));
                ctx.Flush();
            });
            self.sender.dev.GetDeviceRemovedReason()?;
            self.dev12.GetDeviceRemovedReason()
        }
    }
}
