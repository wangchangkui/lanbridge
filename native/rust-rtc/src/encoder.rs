#[cfg(windows)]
mod win_mf {
    use bytes::Bytes;
    use std::ptr;
    use windows::core::{Interface, GUID, VARIANT};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

    // Standard Windows CodecAPI GUIDs
    const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
        GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
    const CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
        GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
    const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
        GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
    const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
        GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d263ee4);
    const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID =
        GUID::from_u128(0xc3f181a1_e059_4c89_a3b8_b03b0f561c72);

    fn make_variant_bool(val: bool) -> VARIANT {
        VARIANT::from(val)
    }

    fn make_variant_u32(val: u32) -> VARIANT {
        VARIANT::from(val)
    }

    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        ((hi as u64) << 32) | (lo as u64)
    }

    pub struct MfH264Encoder {
        pub actual_fps: u32,
        pub mft_fps: u32,
        mft: IMFTransform,
        codec_api: Option<ICodecAPI>,
        frame_index: u64,
        frame_duration_100ns: i64,
        provides_own_samples: bool,
        sps_pps_header: Vec<u8>,
    }

    impl MfH264Encoder {
        pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self, String> {
            let width = (width & !1).max(64);
            let height = (height & !1).max(64);
            let requested_fps = fps.clamp(15, 240);

            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                    .map_err(|e| format!("MFStartup failed: {e}"))?;

                let in_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_NV12,
                };
                let out_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_H264,
                };

                let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
                let mut count: u32 = 0;
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&in_info),
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .map_err(|e| format!("MFTEnumEx H264 failed: {e}"))?;

                if count == 0 || activates_ptr.is_null() {
                    return Err("No synchronous Windows Media Foundation H.264 encoder found".into());
                }

                let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
                let first_activate = slice[0]
                    .take()
                    .ok_or("First IMFActivate slot was None")?;
                for item in slice.iter_mut().skip(1) {
                    let _ = item.take();
                }
                CoTaskMemFree(Some(activates_ptr as *const _));

                let mft: IMFTransform = first_activate
                    .ActivateObject()
                    .map_err(|e| format!("ActivateObject IMFTransform failed: {e}"))?;

                let codec_api: Option<ICodecAPI> = mft.cast().ok();
                if let Some(ref api) = codec_api {
                    let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &make_variant_bool(true));
                    let _ = api.SetValue(&CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT, &make_variant_u32(0));
                    let _ = api.SetValue(&CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, &make_variant_u32(15));
                    let _ = api.SetValue(&CODECAPI_AV_ENC_MPV_GOP_SIZE, &make_variant_u32(requested_fps * 2));
                }

                // Negotiate highest MFT metadata rate (H.264 Annex A caps 1080p VUI rate at 172 fps / 144 fps on MS MFT,
                // while synchronous 1-in-1-out ProcessInput/ProcessOutput encodes up to 240+ FPS in real time).
                let mut rate_steps: Vec<u32> = vec![requested_fps];
                for fb in [180u32, 172, 165, 144, 120, 90, 60] {
                    if fb < requested_fps && !rate_steps.contains(&fb) {
                        rate_steps.push(fb);
                    }
                }
                let mut candidates: Vec<(u32, Option<u32>)> = Vec::new();
                for rate in rate_steps {
                    if rate > 60 || width > 1920 || height > 1088 {
                        candidates.push((rate, Some(52)));
                        candidates.push((rate, Some(51)));
                    }
                    candidates.push((rate, None));
                }

                let mut chosen_fps = 0u32;
                let mut last_out_err = String::new();
                for (cand_fps, level_opt) in candidates {
                    let out_type: IMFMediaType = MFCreateMediaType()
                        .map_err(|e| format!("MFCreateMediaType out failed: {e}"))?;
                    out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
                    out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ok();
                    // Keep the quality tier bitrate even when the MFT accepts a
                    // lower fallback frame rate. Reducing bitrate again here
                    // makes high-refresh fallback modes visibly blurrier.
                    out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps).ok();
                    out_type
                        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
                        .ok();
                    out_type
                        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(cand_fps, 1))
                        .ok();
                    out_type
                        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                        .ok();
                    out_type
                        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                        .ok();
                    out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 66).ok();
                    if let Some(lv) = level_opt {
                        out_type.SetUINT32(&MF_MT_MPEG2_LEVEL, lv).ok();
                    }

                    match mft.SetOutputType(0, &out_type, 0) {
                        Ok(()) => {
                            chosen_fps = cand_fps;
                            break;
                        }
                        Err(e) => {
                            last_out_err = format!("{e}");
                        }
                    }
                }

                if chosen_fps == 0 {
                    return Err(format!("SetOutputType H264 failed: {last_out_err}"));
                }
                if let Some(ref api) = codec_api {
                    let _ = api.SetValue(&CODECAPI_AV_ENC_MPV_GOP_SIZE, &make_variant_u32(chosen_fps * 2));
                }

                // 2. Set Input Type (NV12)
                let in_type: IMFMediaType = MFCreateMediaType()
                    .map_err(|e| format!("MFCreateMediaType in failed: {e}"))?;
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ok();
                in_type
                    .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
                    .ok();
                in_type
                    .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(chosen_fps, 1))
                    .ok();
                in_type
                    .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                    .ok();
                in_type
                    .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                    .ok();

                mft.SetInputType(0, &in_type, 0)
                    .map_err(|e| format!("SetInputType NV12 failed: {e}"))?;

                let out_stream_info = mft
                    .GetOutputStreamInfo(0)
                    .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
                let provides_own_samples = (out_stream_info.dwFlags
                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32))
                    != 0;

                // Extract sequence header (SPS/PPS) if available right away
                let mut sps_pps_header = Vec::new();
                if let Ok(cur_out) = mft.GetOutputCurrentType(0) {
                    if let Ok(blob_size) = cur_out.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                        if blob_size > 0 {
                            let mut buf = vec![0u8; blob_size as usize];
                            if cur_out
                                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None)
                                .is_ok()
                            {
                                sps_pps_header = buf;
                            }
                        }
                    }
                }

                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

                Ok(Self {
                    // The worker must pace capture and timestamps at the rate
                    // the MFT actually accepted, otherwise input timestamps run
                    // ahead of the encoder and produce jitter or queued frames.
                    actual_fps: chosen_fps,
                    mft_fps: chosen_fps,
                    mft,
                    codec_api,
                    frame_index: 0,
                    frame_duration_100ns: 10_000_000i64 / (chosen_fps.max(1) as i64),
                    provides_own_samples,
                    sps_pps_header,
                })
            }
        }

        pub fn force_keyframe(&self) {
            if let Some(ref api) = self.codec_api {
                unsafe {
                    let _ = api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &make_variant_u32(1));
                }
            }
        }

        pub fn encode_nv12(&mut self, nv12_bytes: &[u8], force_idr: bool) -> Result<Vec<Bytes>, String> {
            if force_idr || self.frame_index == 0 {
                self.force_keyframe();
            }

            unsafe {
                let media_buf: IMFMediaBuffer = MFCreateMemoryBuffer(nv12_bytes.len() as u32)
                    .map_err(|e| format!("MFCreateMemoryBuffer in failed: {e}"))?;
                let mut dst_ptr: *mut u8 = ptr::null_mut();
                media_buf
                    .Lock(&mut dst_ptr, None, None)
                    .map_err(|e| format!("Buffer Lock failed: {e}"))?;
                ptr::copy_nonoverlapping(nv12_bytes.as_ptr(), dst_ptr, nv12_bytes.len());
                media_buf.Unlock().ok();
                media_buf.SetCurrentLength(nv12_bytes.len() as u32).ok();

                let in_sample: IMFSample =
                    MFCreateSample().map_err(|e| format!("MFCreateSample in failed: {e}"))?;
                in_sample.AddBuffer(&media_buf).ok();
                let pts = (self.frame_index as i64) * self.frame_duration_100ns;
                in_sample.SetSampleTime(pts).ok();
                in_sample.SetSampleDuration(self.frame_duration_100ns).ok();
                self.frame_index += 1;

                self.mft
                    .ProcessInput(0, &in_sample, 0)
                    .map_err(|e| format!("ProcessInput failed: {e}"))?;

                let mut outputs = Vec::new();
                loop {
                    let out_sample_opt = if self.provides_own_samples {
                        None
                    } else {
                        let out_info = self
                            .mft
                            .GetOutputStreamInfo(0)
                            .map_err(|e| format!("GetOutputStreamInfo loop failed: {e}"))?;
                        let alloc_sz = out_info.cbSize.max(256 * 1024);
                        let out_buf = MFCreateMemoryBuffer(alloc_sz)
                            .map_err(|e| format!("MFCreateMemoryBuffer out failed: {e}"))?;
                        let s = MFCreateSample()
                            .map_err(|e| format!("MFCreateSample out failed: {e}"))?;
                        s.AddBuffer(&out_buf).ok();
                        Some(s)
                    };

                    let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                        dwStreamID: 0,
                        pSample: std::mem::ManuallyDrop::new(out_sample_opt),
                        dwStatus: 0,
                        pEvents: std::mem::ManuallyDrop::new(None),
                    }];
                    let mut status = 0u32;
                    let res = self.mft.ProcessOutput(0, &mut out_data, &mut status);
                    // CRITICAL: Use ManuallyDrop::take (NOT .clone()!) so we take ownership without COM AddRef!
                    let sample_res = std::mem::ManuallyDrop::take(&mut out_data[0].pSample);
                    let _ = std::mem::ManuallyDrop::take(&mut out_data[0].pEvents);

                    match res {
                        Ok(()) => {
                            if let Some(sample) = sample_res {
                                if let Ok(contig) = sample.ConvertToContiguousBuffer() {
                                    let mut p_data: *mut u8 = ptr::null_mut();
                                    let mut cur_len: u32 = 0;
                                    if contig.Lock(&mut p_data, None, Some(&mut cur_len)).is_ok() {
                                        if cur_len > 0 && !p_data.is_null() {
                                            let raw_slice =
                                                std::slice::from_raw_parts(p_data, cur_len as usize);
                                            let annex_b = self.ensure_sps_pps_on_idr(raw_slice);
                                            outputs.push(Bytes::from(annex_b));
                                        }
                                        contig.Unlock().ok();
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                                break;
                            } else if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                                if let Ok(avail) = self.mft.GetOutputAvailableType(0, 0) {
                                    let _ = self.mft.SetOutputType(0, &avail, 0);
                                    if let Ok(blob_size) =
                                        avail.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)
                                    {
                                        if blob_size > 0 {
                                            let mut buf = vec![0u8; blob_size as usize];
                                            if avail
                                                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None)
                                                .is_ok()
                                            {
                                                self.sps_pps_header = buf;
                                            }
                                        }
                                    }
                                }
                                continue;
                            } else {
                                break;
                            }
                        }
                    }
                }
                Ok(outputs)
            }
        }

        /// Ensure every IDR keyframe carries Annex-B SPS & PPS NAL units so iOS/iPadOS Safari
        /// and Chrome WebRTC decoders can synchronize immediately on join or PLI recovery.
        fn ensure_sps_pps_on_idr(&mut self, data: &[u8]) -> Vec<u8> {
            let mut has_sps = false;
            let mut has_idr = false;
            let mut i = 0usize;
            while i + 4 < data.len() {
                let start_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                    3
                } else if data[i] == 0
                    && data[i + 1] == 0
                    && data[i + 2] == 0
                    && data[i + 3] == 1
                {
                    4
                } else {
                    i += 1;
                    continue;
                };
                if i + start_len < data.len() {
                    let nal_type = data[i + start_len] & 0x1F;
                    if nal_type == 7 {
                        has_sps = true;
                    } else if nal_type == 5 {
                        has_idr = true;
                    }
                }
                i += start_len + 1;
            }

            if has_idr && !has_sps && !self.sps_pps_header.is_empty() {
                let mut combined = Vec::with_capacity(self.sps_pps_header.len() + data.len());
                combined.extend_from_slice(&self.sps_pps_header);
                combined.extend_from_slice(data);
                return combined;
            }
            data.to_vec()
        }
    }
}

#[cfg(windows)]
pub use win_mf::MfH264Encoder;
