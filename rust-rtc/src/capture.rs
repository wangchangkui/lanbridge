use serde::{Deserialize, Serialize};

fn default_monitor_hz() -> u32 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorDescriptor {
    pub id: i32,
    #[serde(default)]
    pub cg_display_id: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    #[serde(default = "default_monitor_hz")]
    pub hz: u32,
    pub primary: bool,
    #[serde(skip)]
    pub adapter_idx: u32,
    #[serde(skip)]
    pub output_idx: u32,
}

#[cfg(windows)]
mod win_dxgi {
    use super::MonitorDescriptor;
    use std::mem::ManuallyDrop;
    use std::ptr;
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::{POINT, RECT, TRUE};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplaySettingsW,
        GetDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW,
        DIB_RGB_COLORS, ENUM_CURRENT_SETTINGS, SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CURSORINFO, CURSOR_SHOWING, GetCursorInfo};

    // Crisp 18x18 pointer cursor bitmap: 0 = transparent, 1 = dark border (Y=20), 2 = bright white fill (Y=242)
    const CURSOR_MASK: [&[u8; 14]; 19] = [
        b"\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x01\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x02\x01\x00\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x02\x02\x01\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x02\x02\x02\x01\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x02\x02\x02\x02\x01\x00\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x02\x02\x02\x02\x02\x01\x00\x00\x00",
        b"\x01\x02\x02\x02\x02\x02\x02\x01\x01\x01\x01\x01\x00\x00",
        b"\x01\x02\x02\x02\x01\x02\x02\x01\x00\x00\x00\x00\x00\x00",
        b"\x01\x02\x02\x01\x01\x02\x02\x02\x01\x00\x00\x00\x00\x00",
        b"\x01\x02\x01\x00\x00\x01\x02\x02\x01\x00\x00\x00\x00\x00",
        b"\x01\x01\x00\x00\x00\x01\x02\x02\x02\x01\x00\x00\x00\x00",
        b"\x01\x00\x00\x00\x00\x00\x01\x02\x02\x01\x00\x00\x00\x00",
        b"\x00\x00\x00\x00\x00\x00\x01\x02\x02\x01\x00\x00\x00\x00",
        b"\x00\x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00",
    ];

    pub fn enumerate_monitors() -> Vec<MonitorDescriptor> {
        let mut raw: Vec<(bool, i32, i32, u32, u32, u32, u32, u32)> = Vec::new();
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return Vec::new();
            };
            let mut a_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(a_idx) {
                let mut o_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(o_idx) {
                    if let Ok(desc) = output.GetDesc() {
                        if desc.AttachedToDesktop.as_bool() {
                            let rc = desc.DesktopCoordinates;
                            let w = (rc.right - rc.left).max(1) as u32;
                            let h = (rc.bottom - rc.top).max(1) as u32;
                            let is_primary = rc.left == 0 && rc.top == 0;
                            let mut hz = 60u32;
                            let mut dm = DEVMODEW {
                                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                                ..Default::default()
                            };
                            if EnumDisplaySettingsW(
                                PCWSTR(desc.DeviceName.as_ptr()),
                                ENUM_CURRENT_SETTINGS,
                                &mut dm,
                            )
                            .as_bool()
                            {
                                if (24..=500).contains(&dm.dmDisplayFrequency) {
                                    hz = dm.dmDisplayFrequency;
                                }
                            }
                            raw.push((is_primary, rc.left, rc.top, w, h, hz, a_idx, o_idx));
                        }
                    }
                    o_idx += 1;
                }
                a_idx += 1;
            }
        }

        raw.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));

        raw.into_iter()
            .enumerate()
            .map(|(idx, (primary, x, y, w, h, hz, adapter_idx, output_idx))| {
                let label = if primary {
                    format!("主屏 ({w}×{h} · {hz}Hz)")
                } else {
                    format!("副屏 {} ({w}×{h} · {hz}Hz)", idx + 1)
                };
                MonitorDescriptor {
                    id: idx as i32,
                    cg_display_id: 0,
                    name: label,
                    x,
                    y,
                    w,
                    h,
                    hz,
                    primary,
                    adapter_idx,
                    output_idx,
                }
            })
            .collect()
    }

    pub struct DxgiNv12Capturer {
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
        dupl: IDXGIOutputDuplication,
        last_nv12: Vec<u8>,
        has_frame: bool,
        dupl_lost_streak: u32,
        dupl_needs_frame: bool,
    }

    unsafe fn build_vp_pipeline(
        device: &ID3D11Device,
        video_dev: &ID3D11VideoDevice,
        video_ctx: &ID3D11VideoContext,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
    ) -> Result<
        (
            ID3D11VideoProcessorEnumerator,
            ID3D11VideoProcessor,
            ID3D11Texture2D,
            ID3D11VideoProcessorOutputView,
            ID3D11Texture2D,
        ),
        String,
    > {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let vp_enum = video_dev
            .CreateVideoProcessorEnumerator(&content_desc)
            .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
        let vp = video_dev
            .CreateVideoProcessor(&vp_enum, 0)
            .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;

        let src_rc = RECT {
            left: 0,
            top: 0,
            right: in_w as i32,
            bottom: in_h as i32,
        };
        let dst_rc = RECT {
            left: 0,
            top: 0,
            right: out_w as i32,
            bottom: out_h as i32,
        };
        video_ctx.VideoProcessorSetStreamSourceRect(&vp, 0, TRUE, Some(&src_rc));
        video_ctx.VideoProcessorSetStreamDestRect(&vp, 0, TRUE, Some(&dst_rc));
        video_ctx.VideoProcessorSetOutputTargetRect(&vp, TRUE, Some(&dst_rc));

        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: out_w,
            Height: out_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut nv12_rt: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&rt_desc, None, Some(&mut nv12_rt))
            .map_err(|e| format!("CreateTexture2D NV12 RT failed: {e}"))?;
        let nv12_rt = nv12_rt.ok_or("nv12_rt None")?;

        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut nv12_out_view: Option<ID3D11VideoProcessorOutputView> = None;
        video_dev
            .CreateVideoProcessorOutputView(&nv12_rt, &vp_enum, &out_view_desc, Some(&mut nv12_out_view))
            .map_err(|e| format!("CreateVideoProcessorOutputView failed: {e}"))?;
        let nv12_out_view = nv12_out_view.ok_or("nv12_out_view None")?;

        let st_desc = D3D11_TEXTURE2D_DESC {
            Width: out_w,
            Height: out_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut nv12_staging: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&st_desc, None, Some(&mut nv12_staging))
            .map_err(|e| format!("CreateTexture2D NV12 Staging failed: {e}"))?;
        let nv12_staging = nv12_staging.ok_or("nv12_staging None")?;

        Ok((vp_enum, vp, nv12_rt, nv12_out_view, nv12_staging))
    }

    impl DxgiNv12Capturer {
        pub fn new(mon: MonitorDescriptor, out_w: u32, out_h: u32) -> Result<Self, String> {
            let out_w = (out_w & !1).max(64);
            let out_h = (out_h & !1).max(64);

            unsafe {
                let factory = CreateDXGIFactory1::<IDXGIFactory1>()
                    .map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
                let adapter = factory
                    .EnumAdapters1(mon.adapter_idx)
                    .map_err(|e| format!("EnumAdapters1 failed: {e}"))?;
                let output = adapter
                    .EnumOutputs(mon.output_idx)
                    .map_err(|e| format!("EnumOutputs failed: {e}"))?;
                let output1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("Cast IDXGIOutput1 failed: {e}"))?;

                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

                let device = device.ok_or("D3D11Device is None")?;
                let context = context.ok_or("D3D11DeviceContext is None")?;
                let dupl = output1
                    .DuplicateOutput(&device)
                    .map_err(|e| format!("DuplicateOutput failed: {e}"))?;

                let video_dev: ID3D11VideoDevice = device
                    .cast()
                    .map_err(|e| format!("ID3D11VideoDevice cast failed: {e}"))?;
                let video_ctx: ID3D11VideoContext = context
                    .cast()
                    .map_err(|e| format!("ID3D11VideoContext cast failed: {e}"))?;

                // Persistent VRAM cache of full-resolution desktop BGRA texture for instant quality rescaling
                let desk_desc = D3D11_TEXTURE2D_DESC {
                    Width: mon.w,
                    Height: mon.h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut desktop_tex: Option<ID3D11Texture2D> = None;
                device
                    .CreateTexture2D(&desk_desc, None, Some(&mut desktop_tex))
                    .map_err(|e| format!("CreateTexture2D desktop_tex failed: {e}"))?;
                let desktop_tex = desktop_tex.ok_or("desktop_tex None")?;

                let (vp_enum, vp, nv12_rt, nv12_out_view, nv12_staging) =
                    build_vp_pipeline(&device, &video_dev, &video_ctx, mon.w, mon.h, out_w, out_h)?;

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
                    dupl,
                    last_nv12: vec![0u8; nv12_len],
                    has_frame: false,
                    dupl_lost_streak: 0,
                    dupl_needs_frame: false,
                })
            }
        }

        fn reopen_duplication(&mut self) -> Result<(), String> {
            unsafe {
                let factory = CreateDXGIFactory1::<IDXGIFactory1>()
                    .map_err(|e| format!("Factory reopen failed: {e}"))?;
                let adapter = factory
                    .EnumAdapters1(self.mon.adapter_idx)
                    .map_err(|e| format!("Adapter reopen failed: {e}"))?;
                let output = adapter
                    .EnumOutputs(self.mon.output_idx)
                    .map_err(|e| format!("Output reopen failed: {e}"))?;
                let output1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("Cast reopen failed: {e}"))?;
                self.dupl = output1
                    .DuplicateOutput(&self.device)
                    .map_err(|e| format!("DuplicateOutput reopen failed: {e}"))?;
                Ok(())
            }
        }

        /// Resize output NV12 pipeline on the fly (e.g. Smooth <-> HD <-> Original) WITHOUT dropping
        /// `IDXGIOutputDuplication` or losing the current cached desktop texture on a static screen!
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
                    self.mon.w,
                    self.mon.h,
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
                .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;

            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: TRUE,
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
            blt_res.map_err(|e| format!("VideoProcessorBlt failed: {e}"))?;

            self.context.CopyResource(&self.nv12_staging, &self.nv12_rt);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.nv12_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Staging Map failed: {e}"))?;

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

        /// One-time GDI BitBlt fallback if the remote desktop is 100% motionless when a viewer connects,
        /// so the viewer receives an instant crisp H.264 IDR keyframe in < 15ms without waiting for DWM repaint.
        unsafe fn seed_initial_frame_via_gdi(&mut self) -> bool {
            let hdc_screen = GetDC(None);
            if hdc_screen.is_invalid() {
                return false;
            }
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            if hdc_mem.is_invalid() {
                let _ = ReleaseDC(None, hdc_screen);
                return false;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.mon.w as i32,
                    biHeight: -(self.mon.h as i32), // Top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: self.mon.w * self.mon.h * 4,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits_ptr: *mut std::ffi::c_void = ptr::null_mut();
            let Ok(hbmp) = CreateDIBSection(hdc_screen, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
                let _ = DeleteDC(hdc_mem);
                let _ = ReleaseDC(None, hdc_screen);
                return false;
            };
            if hbmp.is_invalid() || bits_ptr.is_null() {
                if !hbmp.is_invalid() {
                    let _ = DeleteObject(hbmp);
                }
                let _ = DeleteDC(hdc_mem);
                let _ = ReleaseDC(None, hdc_screen);
                return false;
            }

            let old = SelectObject(hdc_mem, hbmp);
            let blt_ok = BitBlt(
                hdc_mem,
                0,
                0,
                self.mon.w as i32,
                self.mon.h as i32,
                hdc_screen,
                self.mon.x,
                self.mon.y,
                SRCCOPY,
            )
            .is_ok();

            let mut seeded = false;
            if blt_ok {
                self.context.UpdateSubresource(
                    &self.desktop_tex,
                    0,
                    None,
                    bits_ptr,
                    self.mon.w * 4,
                    0,
                );
                let tex = self.desktop_tex.clone();
                if self.convert_tex_to_last_nv12(&tex).is_ok() {
                    self.has_frame = true;
                    seeded = true;
                }
            }

            let _ = SelectObject(hdc_mem, old);
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(None, hdc_screen);
            seeded
        }

        /// Capture next NV12 frame into `out_buf` (with live hardware cursor position overlaid).
        /// Once seeded (`has_frame == true`), uses non-blocking `0 ms` DXGI poll so the 60 Hz encoder
        /// never stalls waiting on DWM when the desktop is stationary!
        pub fn capture_nv12(&mut self, timeout_ms: u32, out_buf: &mut Vec<u8>) -> Result<bool, String> {
            let expected_len = (self.out_w as usize) * (self.out_h as usize) * 3 / 2;
            if out_buf.len() != expected_len {
                out_buf.resize(expected_len, 0);
            }

            let poll_ms = if self.has_frame && !self.dupl_needs_frame { 0 } else { timeout_ms };

            unsafe {
                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                let acq = self.dupl.AcquireNextFrame(poll_ms, &mut frame_info, &mut resource);

                match acq {
                    Ok(()) => {
                        self.dupl_lost_streak = 0;
                        self.dupl_needs_frame = false;
                        let res = resource.ok_or("AcquireNextFrame returned None resource")?;
                        let copy_res = res
                            .cast::<ID3D11Texture2D>()
                            .map_err(|e| format!("Cast ID3D11Texture2D failed: {e}"));
                        if let Ok(src_tex) = &copy_res {
                            self.context.CopyResource(&self.desktop_tex, src_tex);
                        }
                        let _ = self.dupl.ReleaseFrame();
                        let _ = copy_res?;

                        let tex = self.desktop_tex.clone();
                        self.convert_tex_to_last_nv12(&tex)?;
                        self.has_frame = true;
                    }
                    Err(err) => {
                        if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                            if self.dupl_needs_frame {
                                // Still transitioning or desktop motionless right after reopen.
                                self.dupl_needs_frame = false;
                                let _ = self.seed_initial_frame_via_gdi();
                            }
                            if !self.has_frame && !self.seed_initial_frame_via_gdi() {
                                return Ok(false);
                            }
                        } else if err.code() == DXGI_ERROR_ACCESS_LOST
                            || err.code() == DXGI_ERROR_INVALID_CALL
                        {
                            self.dupl_lost_streak += 1;
                            if self.dupl_lost_streak > 3 {
                                return Err(format!(
                                    "Persistent DXGI access lost ({}) after {} attempts",
                                    err.code().0,
                                    self.dupl_lost_streak
                                ));
                            }
                            // Propagate reopen errors so lib.rs performs a full D3D11 + DXGI + encoder rebuild
                            // instead of serving a frozen last_nv12 frame forever with only the cursor moving.
                            if let Err(re_err) = self.reopen_duplication() {
                                return Err(format!("DXGI duplication reopen failed: {re_err}"));
                            }
                            self.dupl_needs_frame = true;
                            return Ok(false);
                        } else {
                            return Err(format!("AcquireNextFrame error: {err}"));
                        }
                    }
                }

                // Clone clean base NV12 frame and stamp current hardware cursor position in ~5 microseconds
                out_buf.copy_from_slice(&self.last_nv12);
                self.overlay_cursor_on_nv12(out_buf);
                Ok(true)
            }
        }

        unsafe fn overlay_cursor_on_nv12(&self, nv12: &mut [u8]) {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                flags: Default::default(),
                hCursor: Default::default(),
                ptScreenPos: POINT::default(),
            };
            if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
                return;
            }
            let px = ci.ptScreenPos.x;
            let py = ci.ptScreenPos.y;
            if px < self.mon.x
                || py < self.mon.y
                || px >= self.mon.x + self.mon.w as i32
                || py >= self.mon.y + self.mon.h as i32
            {
                return;
            }

            let cx = (((px - self.mon.x) as f32) * (self.out_w as f32) / (self.mon.w as f32)) as i32;
            let cy = (((py - self.mon.y) as f32) * (self.out_h as f32) / (self.mon.h as f32)) as i32;
            let w = self.out_w as i32;
            let h = self.out_h as i32;
            let uv_offset = (w * h) as usize;

            for (dy, row_mask) in CURSOR_MASK.iter().enumerate() {
                let ty = cy + dy as i32;
                if ty < 0 || ty >= h {
                    continue;
                }
                for (dx, &px_val) in row_mask.iter().enumerate() {
                    if px_val == 0 {
                        continue;
                    }
                    let tx = cx + dx as i32;
                    if tx < 0 || tx >= w {
                        continue;
                    }
                    let y_luma = if px_val == 2 { 242u8 } else { 18u8 };
                    nv12[(ty * w + tx) as usize] = y_luma;
                    // Neutral chroma (128, 128) so cursor stays pure crisp white/black without color bleeding
                    let uv_idx = uv_offset + ((ty / 2) * w + (tx & !1)) as usize;
                    if uv_idx + 1 < nv12.len() {
                        nv12[uv_idx] = 128;
                        nv12[uv_idx + 1] = 128;
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
pub use win_dxgi::{enumerate_monitors, DxgiNv12Capturer};
