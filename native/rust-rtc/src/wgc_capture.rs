#[cfg(windows)]
mod win_wgc {
    use std::mem::ManuallyDrop;
    use std::ptr;
    use std::time::{Duration, Instant};

    use windows::core::{factory, Interface};
    use windows::Graphics::Capture::{
        Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    use crate::capture::{build_vp_pipeline, draw_cursor_on_nv12, MonitorDescriptor};

    pub struct WgcNv12Capturer {
        pub mon: MonitorDescriptor,
        pub out_w: u32,
        pub out_h: u32,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        video_dev: ID3D11VideoDevice,
        video_ctx: ID3D11VideoContext,
        vp_enum: ID3D11VideoProcessorEnumerator,
        vp: ID3D11VideoProcessor,
        desktop_tex: ID3D11Texture2D,
        nv12_rt: ID3D11Texture2D,
        nv12_out_view: ID3D11VideoProcessorOutputView,
        nv12_staging: ID3D11Texture2D,
        // WGC objects kept alive for the session lifetime
        _d3d_rt_device: IDirect3DDevice,
        _item: GraphicsCaptureItem,
        frame_pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        content_size: SizeInt32,
        cursor_in_frame: bool,
        last_nv12: Vec<u8>,
        has_frame: bool,
    }

    impl WgcNv12Capturer {
        pub fn new(mon: MonitorDescriptor, out_w: u32, out_h: u32) -> Result<Self, String> {
            let out_w = (out_w & !1).max(64);
            let out_h = (out_h & !1).max(64);

            unsafe {
                // Ensure WinRT is initialized on the capture worker thread.
                // RPC_E_CHANGED_MODE (0x80010106) means the thread already initialized COM as STA; safe to continue.
                let _ = RoInitialize(RO_INIT_MULTITHREADED);

                let supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
                if !supported {
                    return Err("Windows Graphics Capture (WGC) is not supported on this OS".into());
                }

                let center = POINT {
                    x: mon.x + (mon.w as i32) / 2,
                    y: mon.y + (mon.h as i32) / 2,
                };
                let hmonitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
                if hmonitor.is_invalid() {
                    return Err("MonitorFromPoint returned invalid HMONITOR".into());
                }

                // Prefer the monitor's adapter; fall back to default hardware adapter for cross-GPU laptops.
                let (device, context) = create_d3d11_device(mon.adapter_idx)?;
                let dxgi_dev: IDXGIDevice = device
                    .cast()
                    .map_err(|e| format!("Cast IDXGIDevice failed: {e}"))?;
                let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev)
                    .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}"))?;
                let d3d_rt_device: IDirect3DDevice = inspectable
                    .cast()
                    .map_err(|e| format!("Cast IDirect3DDevice failed: {e}"))?;

                let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(|e| format!("Get IGraphicsCaptureItemInterop factory failed: {e}"))?;
                let item: GraphicsCaptureItem = interop
                    .CreateForMonitor(hmonitor)
                    .map_err(|e| format!("CreateForMonitor failed: {e}"))?;
                let content_size = item
                    .Size()
                    .map_err(|e| format!("GraphicsCaptureItem.Size failed: {e}"))?;
                if content_size.Width <= 0 || content_size.Height <= 0 {
                    return Err("GraphicsCaptureItem returned empty dimensions".into());
                }

                // CreateFreeThreaded does NOT require a DispatcherQueue / message pump on this thread.
                let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &d3d_rt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    content_size,
                )
                .map_err(|e| format!("CreateFreeThreaded frame pool failed: {e}"))?;

                let session = frame_pool
                    .CreateCaptureSession(&item)
                    .map_err(|e| format!("CreateCaptureSession failed: {e}"))?;

                // Remove the Windows privacy yellow border on Win11 / Win10 2104+ (best-effort).
                let _ = session.SetIsBorderRequired(false);

                // Capture the real OS cursor (I-beam, resize arrows, game cursor) directly in GPU frames.
                let cursor_in_frame = session.SetIsCursorCaptureEnabled(true).is_ok();

                session
                    .StartCapture()
                    .map_err(|e| format!("StartCapture failed: {e}"))?;

                let video_dev: ID3D11VideoDevice = device
                    .cast()
                    .map_err(|e| format!("ID3D11VideoDevice cast failed: {e}"))?;
                let video_ctx: ID3D11VideoContext = context
                    .cast()
                    .map_err(|e| format!("ID3D11VideoContext cast failed: {e}"))?;

                let src_w = content_size.Width as u32;
                let src_h = content_size.Height as u32;
                let desktop_tex = create_desktop_tex(&device, src_w, src_h)?;
                let (vp_enum, vp, nv12_rt, nv12_out_view, nv12_staging) =
                    build_vp_pipeline(&device, &video_dev, &video_ctx, src_w, src_h, out_w, out_h)?;

                let nv12_len = (out_w as usize) * (out_h as usize) * 3 / 2;
                Ok(Self {
                    mon,
                    out_w,
                    out_h,
                    device,
                    context,
                    video_dev,
                    video_ctx,
                    vp_enum,
                    vp,
                    desktop_tex,
                    nv12_rt,
                    nv12_out_view,
                    nv12_staging,
                    _d3d_rt_device: d3d_rt_device,
                    _item: item,
                    frame_pool,
                    session,
                    content_size,
                    cursor_in_frame,
                    last_nv12: vec![0u8; nv12_len],
                    has_frame: false,
                })
            }
        }

        pub fn resize_output(&mut self, out_w: u32, out_h: u32) -> Result<(), String> {
            let out_w = (out_w & !1).max(64);
            let out_h = (out_h & !1).max(64);
            if self.out_w == out_w && self.out_h == out_h {
                return Ok(());
            }
            unsafe {
                let (vp_enum, vp, nv12_rt, nv12_out_view, nv12_staging) = build_vp_pipeline(
                    &self.device,
                    &self.video_dev,
                    &self.video_ctx,
                    self.content_size.Width as u32,
                    self.content_size.Height as u32,
                    out_w,
                    out_h,
                )?;
                self.vp_enum = vp_enum;
                self.vp = vp;
                self.nv12_rt = nv12_rt;
                self.nv12_out_view = nv12_out_view;
                self.nv12_staging = nv12_staging;
                self.out_w = out_w;
                self.out_h = out_h;
                self.last_nv12.resize((out_w as usize) * (out_h as usize) * 3 / 2, 0);
                if self.has_frame {
                    let tex = self.desktop_tex.clone();
                    self.convert_tex_to_last_nv12(&tex)?;
                }
            }
            Ok(())
        }

        pub fn capture_nv12(&mut self, timeout_ms: u32, out_buf: &mut Vec<u8>) -> Result<bool, String> {
            let expected_len = (self.out_w as usize) * (self.out_h as usize) * 3 / 2;
            if out_buf.len() != expected_len {
                out_buf.resize(expected_len, 0);
            }

            // Drain queued frames and keep only the newest one for minimum latency.
            let mut latest_frame = self.frame_pool.TryGetNextFrame().ok();
            while let Ok(next) = self.frame_pool.TryGetNextFrame() {
                drop(latest_frame);
                latest_frame = Some(next);
            }

            // On the very first frame, wait briefly so the viewer receives an immediate IDR keyframe.
            if latest_frame.is_none() && !self.has_frame && timeout_ms > 0 {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
                while Instant::now() < deadline {
                    if let Ok(f) = self.frame_pool.TryGetNextFrame() {
                        latest_frame = Some(f);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }

            if let Some(frame) = latest_frame {
                let size = frame
                    .ContentSize()
                    .map_err(|e| format!("WGC frame ContentSize failed: {e}"))?;
                if size.Width <= 0 || size.Height <= 0 {
                    return Ok(self.has_frame);
                }
                if size.Width != self.content_size.Width || size.Height != self.content_size.Height {
                    // Display resolution changed (e.g. fullscreen game switch) — trigger clean rebuild.
                    return Err(format!(
                        "WGC content size changed from {}x{} to {}x{}",
                        self.content_size.Width, self.content_size.Height, size.Width, size.Height
                    ));
                }

                let surface = frame
                    .Surface()
                    .map_err(|e| format!("WGC frame Surface failed: {e}"))?;
                unsafe {
                    let access: IDirect3DDxgiInterfaceAccess = surface
                        .cast()
                        .map_err(|e| format!("Cast IDirect3DDxgiInterfaceAccess failed: {e}"))?;
                    let src_tex: ID3D11Texture2D = access
                        .GetInterface()
                        .map_err(|e| format!("GetInterface ID3D11Texture2D failed: {e}"))?;
                    self.context.CopyResource(&self.desktop_tex, &src_tex);
                    let tex = self.desktop_tex.clone();
                    self.convert_tex_to_last_nv12(&tex)?;
                }
                self.has_frame = true;
            }

            if !self.has_frame {
                return Ok(false);
            }

            out_buf.copy_from_slice(&self.last_nv12);
            if !self.cursor_in_frame {
                unsafe {
                    draw_cursor_on_nv12(&self.mon, self.out_w, self.out_h, out_buf);
                }
            }
            Ok(true)
        }

        unsafe fn convert_tex_to_last_nv12(&mut self, src_tex: &ID3D11Texture2D) -> Result<(), String> {
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
            self.video_dev
                .CreateVideoProcessorInputView(src_tex, &self.vp_enum, &in_desc, Some(&mut in_view))
                .map_err(|e| format!("WGC CreateVideoProcessorInputView failed: {e}"))?;

            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: windows::Win32::Foundation::TRUE,
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(in_view),
                ppFutureSurfaces: ptr::null_mut(),
                ppPastSurfacesRight: ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: ptr::null_mut(),
            };

            let blt_res = self.video_ctx.VideoProcessorBlt(
                &self.vp,
                &self.nv12_out_view,
                0,
                std::slice::from_ref(&stream),
            );
            let _ = ManuallyDrop::into_inner(stream.pInputSurface);
            blt_res.map_err(|e| format!("WGC VideoProcessorBlt failed: {e}"))?;

            self.context.CopyResource(&self.nv12_staging, &self.nv12_rt);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.nv12_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("WGC Staging Map failed: {e}"))?;

            let pitch = mapped.RowPitch as usize;
            let w = self.out_w as usize;
            let h = self.out_h as usize;
            let src_ptr = mapped.pData as *const u8;

            for row in 0..h {
                let src_row = std::slice::from_raw_parts(src_ptr.add(row * pitch), w);
                self.last_nv12[row * w..(row + 1) * w].copy_from_slice(src_row);
            }
            let uv_src_base = src_ptr.add(h * pitch);
            let uv_dst_base = w * h;
            for row in 0..(h / 2) {
                let src_row = std::slice::from_raw_parts(uv_src_base.add(row * pitch), w);
                self.last_nv12[uv_dst_base + row * w..uv_dst_base + (row + 1) * w]
                    .copy_from_slice(src_row);
            }

            self.context.Unmap(&self.nv12_staging, 0);
            Ok(())
        }
    }

    impl Drop for WgcNv12Capturer {
        fn drop(&mut self) {
            let _ = self.session.Close();
            let _ = self.frame_pool.Close();
        }
    }

    unsafe fn create_d3d11_device(adapter_idx: u32) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            if let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                if D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .is_ok()
                {
                    if let (Some(d), Some(c)) = (device, context) {
                        return Ok((d, c));
                    }
                }
            }
        }

        // Cross-GPU fallback: let Windows pick the default hardware adapter.
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| format!("WGC D3D11CreateDevice fallback failed: {e}"))?;
        Ok((
            device.ok_or("WGC D3D11Device is None")?,
            context.ok_or("WGC D3D11DeviceContext is None")?,
        ))
    }

    unsafe fn create_desktop_tex(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
        let desk_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desk_desc, None, Some(&mut tex))
            .map_err(|e| format!("WGC CreateTexture2D desktop_tex failed: {e}"))?;
        tex.ok_or_else(|| "WGC desktop_tex None".into())
    }
}

#[cfg(windows)]
pub use win_wgc::WgcNv12Capturer;
