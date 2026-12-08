//! M3 automated loopback + RTX 4060 hardware decode/render verification suite.

use std::io::Write;
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use lumadesk_encode::{EncoderConfig, VideoEncoder};
use lumadesk_proto::media::{CursorPosPacket, VideoCodecId};
use opus_pure::{Application, OpusDecoder, OpusEncoder, MAX_PACKET_BYTES, MAX_PACKET_SAMPLES};
use strata_core::v5::session::CursorShape;
use strata_win_player::decoder::{DecoderStreamConfig, VideoDecoder};
use strata_win_player::input::{HookAction, KeyboardStateMachine};
use strata_win_player::nvdec::NvdecDecoder;
use strata_win_player::renderer::{compute_aspect_fit, create_video_d3d11_device, D3D11Renderer};
use strata_win_player::window::{toggle_webview_visibility, WindowEmbedState};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, RegisterClassExW,
    GWL_STYLE, WNDCLASSEXW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

#[test]
fn m3_win32_webview_hide_restore_opus_roundtrip_and_keyboard_safety() -> Result<()> {
    // 1. Real Win32 parent + WebView-like child HWND SW_HIDE / SW_SHOW toggle
    unsafe {
        unsafe extern "system" fn nop_wndproc(
            h: HWND,
            m: u32,
            w: WPARAM,
            l: LPARAM,
        ) -> LRESULT {
            DefWindowProcW(h, m, w, l)
        }
        let hinst = GetModuleHandleW(None)?;
        let cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(nop_wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("StrataM3TestHostWnd"),
            ..Default::default()
        };
        RegisterClassExW(&cls);
        let parent = CreateWindowExW(
            Default::default(),
            w!("StrataM3TestHostWnd"),
            w!("Parent"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            640,
            400,
            None,
            None,
            hinst,
            None,
        )?;
        let fake_webview = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("WebView"),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            640,
            400,
            parent,
            None,
            hinst,
            None,
        )?;
        let has_ws_visible = || (GetWindowLongPtrW(fake_webview, GWL_STYLE) as u32 & WS_VISIBLE.0) != 0;
        assert!(has_ws_visible());
        toggle_webview_visibility(fake_webview, false);
        assert!(!has_ws_visible());
        toggle_webview_visibility(fake_webview, true);
        assert!(has_ws_visible());
        let _ = DestroyWindow(fake_webview);
        let _ = DestroyWindow(parent);
    }

    // 2. Opus encode/decode stereo 48kHz 20ms frame
    let mut enc = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
    let mut dec = OpusDecoder::new(48_000, 2).unwrap();
    let mut pcm = vec![0.0f32; 960 * 2];
    for i in 0..960 {
        let s = (i as f32 * 0.04).sin() * 0.25;
        pcm[i * 2] = s;
        pcm[i * 2 + 1] = s;
    }
    let mut pkt = vec![0u8; MAX_PACKET_BYTES];
    let n = enc.encode(&pcm, 960, &mut pkt).unwrap();
    let mut out = vec![0.0f32; MAX_PACKET_SAMPLES * 2];
    let decoded_samples = dec.decode(&pkt[..n], MAX_PACKET_SAMPLES, &mut out).unwrap();
    assert_eq!(decoded_samples, 960);

    // 3. Aspect-fit viewport mapping + Win32 keyboard hook state checks
    let vp = compute_aspect_fit(1920, 1200, 1920, 1080);
    assert!((vp.top - 60.0).abs() < 0.01);
    let (nx, ny) = vp.client_to_video_norm(960.0, 600.0).unwrap();
    assert!((nx - 0.5).abs() < 0.001 && (ny - 0.5).abs() < 0.001);

    let mut sm = KeyboardStateMachine::default();
    sm.set_active(true, true);
    let _ = sm.handle_ll_key(VK_LWIN.0, 0x5B, 0);
    let _ = sm.handle_ll_key(VK_SNAPSHOT.0, 0x37, 0);
    let _ = sm.handle_ll_key(VK_LCONTROL.0, 0x1D, 0);
    let _ = sm.handle_ll_key(VK_LMENU.0, 0x38, 0);
    let _ = sm.handle_ll_key(VK_LSHIFT.0, 0x2A, 0);
    assert!(matches!(
        sm.handle_ll_key(VK_BACK.0, 0x0E, 0),
        HookAction::EmergencyRelease { .. }
    ));
    let mut embed = WindowEmbedState::default();
    embed.enter_streaming(Instant::now());
    assert!(!embed.webview_visible && embed.d3d_visible);
    embed.exit_session();
    assert!(embed.webview_visible && !embed.d3d_visible);
    Ok(())
}

struct TestHwnd(HWND);
impl Drop for TestHwnd {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn create_hidden_swapchain_hwnd(w: i32, h: i32) -> Result<TestHwnd> {
    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(h, m, w, l)
    }
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("StrataM3HwGateWnd"),
            ..Default::default()
        };
        RegisterClassExW(&cls);
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("StrataM3HwGateWnd"),
            w!("Strata M3 Hardware Gate"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            w,
            h,
            None,
            None,
            hinst,
            None,
        )?;
        Ok(TestHwnd(hwnd))
    }
}

fn create_enc_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut dev: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
    }
    Ok((dev.context("null enc dev")?, ctx.context("null enc ctx")?))
}

fn make_bgra_gradient_texture(
    dev: &ID3D11Device,
    w: u32,
    h: u32,
    seed: u32,
) -> Result<ID3D11Texture2D> {
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            pixels[idx] = ((x + seed * 7) % 256) as u8; // B
            pixels[idx + 1] = ((y + seed * 3) % 256) as u8; // G
            pixels[idx + 2] = (((x ^ y) + seed * 11) % 256) as u8; // R
            pixels[idx + 3] = 255;
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: w * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex))? };
    tex.context("null bgra tex")
}

fn make_scrgb_hdr_texture(
    dev: &ID3D11Device,
    w: u32,
    h: u32,
    seed: u32,
) -> Result<ID3D11Texture2D> {
    // 4x u16 IEEE754 half floats per pixel (RGBA16F); 1.0f16 = 0x3C00, 2.0f16 = 0x4000, 0.25f16 = 0x3400
    let mut halfs = vec![0u16; (w * h * 4) as usize];
    let hi = if seed % 2 == 0 { 0x4200u16 } else { 0x4000u16 }; // 3.0 or 2.0 (~240 / 160 nits)
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            halfs[idx] = if (x + seed * 8) % 256 < 128 { hi } else { 0x3800 }; // R
            halfs[idx + 1] = 0x3C00; // G = 1.0
            halfs[idx + 2] = 0x3400; // B = 0.25
            halfs[idx + 3] = 0x3C00; // A = 1.0
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: halfs.as_ptr().cast(),
        SysMemPitch: w * 8,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex))? };
    tex.context("null scrgb tex")
}

fn encode_sequence(
    enc: &mut VideoEncoder,
    enc_ctx: &ID3D11DeviceContext,
    tex_a: &ID3D11Texture2D,
    tex_b: &ID3D11Texture2D,
    frames: usize,
) -> Result<Vec<(Vec<u8>, bool)>> {
    let mut packets = Vec::with_capacity(frames);
    for i in 0..frames {
        let tex = if i % 2 == 0 { tex_a } else { tex_b };
        let out = enc.encode_d3d11_texture(enc_ctx, tex, (i as u64) * 16_666)?;
        for ef in out {
            packets.push((ef.data, ef.is_keyframe));
        }
    }
    Ok(packets)
}

#[test]
#[ignore]
fn m3_rtx4060_hardware_decode_and_render_gate() -> Result<()> {
    let (w, h) = (1920u32, 1080u32);
    let (enc_dev, enc_ctx) = create_enc_d3d11_device()?;
    let bgra_a = make_bgra_gradient_texture(&enc_dev, w, h, 0)?;
    let bgra_b = make_bgra_gradient_texture(&enc_dev, w, h, 3)?;
    let hdr_a = make_scrgb_hdr_texture(&enc_dev, w, h, 0)?;
    let hdr_b = make_scrgb_hdr_texture(&enc_dev, w, h, 1)?;

    let wnd = create_hidden_swapchain_hwnd(1280, 720)?;
    let dec_bundle = create_video_d3d11_device()?;

    // Check NVDEC 4:4:4 availability on local RTX 4060
    let nvdec_444 =
        NvdecDecoder::probe_capabilities(&dec_bundle.device, VideoCodecId::Hevc, true, false)?;
    println!("NVDEC HEVC 4:4:4 capability probe: {nvdec_444}");
    ensure!(nvdec_444, "RTX 4060 must report NVDEC HEVC 4:4:4 support");

    let mut decoder = VideoDecoder::new(dec_bundle.device.clone(), dec_bundle.context.clone());
    let mut renderer = D3D11Renderer::new(
        dec_bundle.device.clone(),
        dec_bundle.context.clone(),
        wnd.0,
        1280,
        720,
    )?;

    // Upload a test cursor sprite for 240Hz overlay testing
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(&vec![255u8; 32 * 32 * 4])?;
    let rgba_deflate = z.finish()?;
    renderer.upload_cursor_shape(&CursorShape {
        id: 1,
        width: 32,
        height: 32,
        hotspot_x: 4,
        hotspot_y: 4,
        rgba_deflate,
    })?;

    struct Scenario {
        label: &'static str,
        codec: VideoCodecId,
        hdr10: bool,
        yuv444: bool,
        allow_nvdec: bool,
        expected_backend: &'static str,
    }

    let scenarios = [
        Scenario {
            label: "H.264 8-bit SDR (MF D3D11)",
            codec: VideoCodecId::H264,
            hdr10: false,
            yuv444: false,
            allow_nvdec: true,
            expected_backend: "MF-D3D11",
        },
        Scenario {
            label: "HEVC 8-bit SDR (MF D3D11)",
            codec: VideoCodecId::Hevc,
            hdr10: false,
            yuv444: false,
            allow_nvdec: true,
            expected_backend: "MF-D3D11",
        },
        Scenario {
            label: "HEVC 10-bit HDR10 P010 (MF D3D11 + G2084 R10G10B10A2)",
            codec: VideoCodecId::Hevc,
            hdr10: true,
            yuv444: false,
            allow_nvdec: true,
            expected_backend: "MF-D3D11",
        },
        Scenario {
            label: "HEVC 4:4:4 TrueColor (NVDEC-444 CUDA->D3D11)",
            codec: VideoCodecId::Hevc,
            hdr10: false,
            yuv444: true,
            allow_nvdec: true,
            expected_backend: "NVDEC-444",
        },
        Scenario {
            label: "HEVC 4:2:0 Forced NVDEC-Off Fallback (MF D3D11)",
            codec: VideoCodecId::Hevc,
            hdr10: false,
            yuv444: false,
            allow_nvdec: false,
            expected_backend: "MF-D3D11",
        },
    ];

    for sc in scenarios {
        decoder.reset();
        renderer.set_force_hdr10_swapchain(sc.hdr10);

        let enc_cfg = EncoderConfig {
            codec: sc.codec,
            src_width: w,
            src_height: h,
            out_width: w,
            out_height: h,
            fps: 60,
            bitrate_kbps: 20_000,
            full_range: true,
            hdr10: sc.hdr10,
            yuv444: sc.yuv444,
        };
        let mut enc = VideoEncoder::new(enc_cfg, Some(&enc_dev), Some(&enc_ctx))?;
        let packets = if sc.hdr10 {
            encode_sequence(&mut enc, &enc_ctx, &hdr_a, &hdr_b, 20)?
        } else {
            encode_sequence(&mut enc, &enc_ctx, &bgra_a, &bgra_b, 20)?
        };
        ensure!(!packets.is_empty(), "{} produced 0 encoded packets", sc.label);

        let dec_cfg = DecoderStreamConfig {
            codec: sc.codec,
            width: w,
            height: h,
            hdr10: sc.hdr10,
            yuv444: sc.yuv444,
            full_range: true,
            allow_nvdec: sc.allow_nvdec,
        };

        let mut decoded_count = 0usize;
        let mut total_ms_samples = Vec::new();
        let mut observed_backend = "";
        let mut observed_hdr = false;
        let mut observed_444 = false;

        for (idx, (bytes, is_kf)) in packets.iter().enumerate() {
            let t0 = Instant::now();
            if let Some(frame) = decoder.decode_frame(dec_cfg, bytes, *is_kf, (idx as u64) * 16_666)? {
                observed_backend = frame.backend;
                observed_hdr = frame.hdr10;
                observed_444 = frame.yuv444;
                renderer.update_cursor_pos(0.25 + (idx as f32 * 0.02), 0.35, true, 1);
                renderer.render_decoded_frame(&frame)?;
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                // Skip frame 0 cold MFT/NVDEC session init when computing steady-state latency
                if decoded_count > 0 {
                    total_ms_samples.push(elapsed_ms);
                }
                decoded_count += 1;
            }
        }

        ensure!(decoded_count >= 15, "{} decoded only {decoded_count} frames", sc.label);
        ensure!(
            observed_backend == sc.expected_backend,
            "{} used backend `{observed_backend}`, expected `{}`",
            sc.label,
            sc.expected_backend
        );
        if sc.hdr10 {
            ensure!(observed_hdr, "HDR10 scenario must emit hdr10=true P010 frame");
            ensure!(
                renderer.hdr10_output_active()
                    && renderer.swap_chain_format() == DXGI_FORMAT_R10G10B10A2_UNORM,
                "HDR10 SwapChain3 must switch to DXGI_FORMAT_R10G10B10A2_UNORM"
            );
        } else {
            ensure!(
                renderer.swap_chain_format() == DXGI_FORMAT_B8G8R8A8_UNORM,
                "SDR SwapChain3 must use DXGI_FORMAT_B8G8R8A8_UNORM"
            );
        }
        if sc.yuv444 {
            ensure!(observed_444, "NVDEC 4:4:4 scenario must preserve yuv444=true");
        }

        let avg_ms: f64 =
            total_ms_samples.iter().sum::<f64>() / total_ms_samples.len().max(1) as f64;
        println!(
            "PASS [{}] backend={} frames={} steady_decode_present_avg={:.2}ms swap_fmt={:?}",
            sc.label,
            observed_backend,
            decoded_count,
            avg_ms,
            renderer.swap_chain_format()
        );
        ensure!(
            avg_ms < 4.0,
            "{} exceeded <4.0ms steady-state decode+present budget: {avg_ms:.2}ms",
            sc.label
        );
    }

    // Exercise 240Hz independent cursor overlay updates without video decode
    let c_start = Instant::now();
    for seq in 0..60 {
        let pos = CursorPosPacket {
            cursor_seq: seq,
            shape_id: 1,
            x_norm: (seq as u16) * 900,
            y_norm: 20_000,
        };
        renderer.update_cursor_pos(
            pos.x_norm as f32 / 65535.0,
            pos.y_norm as f32 / 65535.0,
            true,
            1,
        );
        renderer.present_cached()?;
    }
    let cursor_avg_ms = c_start.elapsed().as_secs_f64() * 1000.0 / 60.0;
    println!("PASS [240Hz Cursor Quad Overlay] 60 cached cursor presents avg={cursor_avg_ms:.2}ms");

    Ok(())
}
