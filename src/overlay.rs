use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::{s, w, Interface, BOOL, HSTRING, PCSTR};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_DRIVER_TYPE_HARDWARE,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGIFactory5, IDXGISwapChain1, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
    DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{
    RoGetActivationFactory, RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_F10, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetClassNameW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow, IsWindowVisible,
    PeekMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, TranslateMessage, UnregisterClassW, LWA_ALPHA, MSG, PM_REMOVE,
    WDA_EXCLUDEFROMCAPTURE, WM_DESTROY, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn reset_stop_requested() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
}

pub fn request_stop() {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

const FULLSCREEN_SHADER: &str = r#"
struct VertexOutput { float4 position : SV_POSITION; float2 uv : TEXCOORD0; };
VertexOutput VSMain(uint vertexId : SV_VertexID) {
    VertexOutput output;
    float2 uv = float2((vertexId << 1) & 2, vertexId & 2);
    output.uv = uv;
    output.position = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return output;
}
Texture2D tex_prev : register(t0);
Texture2D tex_curr : register(t1);
SamplerState linearSampler : register(s0);
cbuffer ScaleParams : register(b0) {
    uint mode;
    float sharpness;
    uint keepAspectRatio;
    uint frame_gen_active;
    float blend_factor;
    float padding;
    float2 sourceSize;
    float2 outputSize;
    float2 padding2;
    float inputFps;
    float outputFps;
    uint showHud;
    uint hudMode;
};
float Luma(float3 color) {
    return dot(color, float3(0.299, 0.587, 0.114));
}
float NeighborhoodDifference(float2 uv, float2 texel) {
    float difference = 0.0;
    [unroll]
    for (int y = -1; y <= 1; ++y) {
        [unroll]
        for (int x = -1; x <= 1; ++x) {
            float2 sampleUv = saturate(uv + float2((float)x, (float)y) * texel);
            float previousLuma = Luma(tex_prev.SampleLevel(linearSampler, sampleUv, 0.0).rgb);
            float currentLuma = Luma(tex_curr.SampleLevel(linearSampler, sampleUv, 0.0).rgb);
            difference += abs(previousLuma - currentLuma);
        }
    }
    return difference / 9.0;
}
float MotionCost(float2 uv, float2 motionPixels, float2 texel, float currentLuma) {
    float2 previousUv = saturate(uv - motionPixels * texel);
    float previousLuma = Luma(tex_prev.SampleLevel(linearSampler, previousUv, 0.0).rgb);
    return abs(previousLuma - currentLuma) + length(motionPixels) * 0.0005;
}
float4 InterpolatedSample(float2 uv, float2 motionPixels, float2 texel, float alpha) {
    float2 motion = motionPixels * texel;
    float2 previousUv = saturate(uv - motion * alpha);
    float2 currentUv = saturate(uv + motion * (1.0 - alpha));
    float4 previousColor = tex_prev.Sample(linearSampler, previousUv);
    float4 currentColor = tex_curr.Sample(linearSampler, currentUv);
    return lerp(previousColor, currentColor, alpha);
}
uint GlyphMask(uint code) {
    switch (code) {
        case 48: return 0x7b6fu;
        case 49: return 0x749au;
        case 50: return 0x72a3u;
        case 51: return 0x38a3u;
        case 52: return 0x49edu;
        case 53: return 0x38cfu;
        case 54: return 0x7aceu;
        case 55: return 0x24a7u;
        case 56: return 0x7befu;
        case 57: return 0x39efu;
        case 65: return 0x5beau;
        case 67: return 0x624eu;
        case 70: return 0x12cfu;
        case 71: return 0x6b4eu;
        case 73: return 0x7497u;
        case 78: return 0x5ffdu;
        case 79: return 0x7b6fu;
        case 80: return 0x12ebu;
        case 83: return 0x388eu;
        case 84: return 0x2497u;
        case 85: return 0x7b6du;
        case 88: return 0x5aadu;
        case 120: return 0x5aadu;
        case 45: return 0x01c0u;
        case 62: return 0x1511u;
        default: return 0u;
    }
}
bool GlyphPixel(uint code, uint x, uint y) {
    if (x >= 3 || y >= 5) return false;
    uint mask = GlyphMask(code);
    return ((mask >> (y * 3 + x)) & 1u) != 0;
}
uint FpsDigit(float fps, uint position) {
    uint value = (uint)clamp(round(fps), 0.0, 999.0);
    if (position == 0 && value < 100) return 32;
    if (position == 1 && value < 10) return 32;
    uint divisor = position == 0 ? 100 : (position == 1 ? 10 : 1);
    return 48 + ((value / divisor) % 10);
}
uint HudLineOneChar(uint index) {
    if (index >= 31) return 32;
    if (index >= 6 && index <= 8) return FpsDigit(inputFps, index - 6);
    if (index >= 24 && index <= 26) return FpsDigit(outputFps, index - 24);
    switch (index) {
        case 0: return 73;
        case 1: return 78;
        case 2: return 80;
        case 3: return 85;
        case 4: return 84;
        case 10: return 70;
        case 11: return 80;
        case 12: return 83;
        case 14: return 45;
        case 15: return 62;
        case 17: return 79;
        case 18: return 85;
        case 19: return 84;
        case 20: return 80;
        case 21: return 85;
        case 22: return 84;
        case 28: return 70;
        case 29: return 80;
        case 30: return 83;
        default: return 32;
    }
}
uint HudLineTwoChar(uint index) {
    if (hudMode == 0) {
        if (index == 0) return 67;
        if (index == 1) return 65;
        if (index == 2) return 83;
        return 32;
    }
    if (index == 0) return 70;
    if (index == 1) return 71;
    if (index == 3) return 120;
    if (index == 4) return 50;
    return 32;
}
float3 DrawHud(float3 color, float2 pixel) {
    if (showHud == 0 || pixel.x < 12.0 || pixel.x >= 292.0 ||
        pixel.y < 12.0 || pixel.y >= 54.0) return color;
    float2 local = pixel - float2(12.0, 12.0);
    color = lerp(color, float3(0.012, 0.018, 0.028), 0.76);
    uint code = 32;
    uint glyphX = 0;
    uint glyphY = 0;
    bool inText = false;
    if (local.y >= 7.0 && local.y < 17.0 && local.x >= 8.0 && local.x < 256.0) {
        float2 textPixel = local - float2(8.0, 7.0);
        uint cellX = (uint)textPixel.x;
        code = HudLineOneChar(cellX / 8);
        glyphX = (uint)(fmod(textPixel.x, 8.0) / 2.0);
        glyphY = (uint)(textPixel.y / 2.0);
        inText = glyphX < 3;
    } else if (local.y >= 25.0 && local.y < 35.0 && local.x >= 8.0 && local.x < 56.0) {
        float2 textPixel = local - float2(8.0, 25.0);
        uint cellX = (uint)textPixel.x;
        code = HudLineTwoChar(cellX / 8);
        glyphX = (uint)(fmod(textPixel.x, 8.0) / 2.0);
        glyphY = (uint)(textPixel.y / 2.0);
        inText = glyphX < 3;
    }
    if (inText && GlyphPixel(code, glyphX, glyphY)) {
        color = lerp(color, float3(0.52, 0.92, 1.0), 0.95);
    }
    return color;
}
float4 PSMain(VertexOutput input) : SV_TARGET {
    float2 uv = input.uv;
    if (keepAspectRatio != 0 && sourceSize.x > 0.0 && sourceSize.y > 0.0 &&
        outputSize.x > 0.0 && outputSize.y > 0.0) {
        float sourceAspect = sourceSize.x / sourceSize.y;
        float outputAspect = outputSize.x / outputSize.y;
        if (outputAspect > sourceAspect) {
            float imageWidth = sourceAspect / outputAspect;
            float left = (1.0 - imageWidth) * 0.5;
            if (uv.x < left || uv.x > left + imageWidth) return float4(0, 0, 0, 1);
            uv.x = (uv.x - left) / imageWidth;
        } else {
            float imageHeight = outputAspect / sourceAspect;
            float top = (1.0 - imageHeight) * 0.5;
            if (uv.y < top || uv.y > top + imageHeight) return float4(0, 0, 0, 1);
            uv.y = (uv.y - top) / imageHeight;
        }
    }
    float2 texel = 1.0 / max(sourceSize, float2(1.0, 1.0));
    float4 center = tex_curr.Sample(linearSampler, uv);
    float2 motionPixels = float2(0.0, 0.0);
    float alpha = saturate(blend_factor);
    if (frame_gen_active != 0 && alpha < 0.999) {
        float currentLuma = Luma(center.rgb);
        if (NeighborhoodDifference(uv, texel) <= 0.018) {
            center = lerp(tex_prev.Sample(linearSampler, uv), center, alpha);
        } else {
            float bestCost = 1.0e20;
            [loop]
            for (int coarseY = -24; coarseY <= 24; coarseY += 8) {
                [loop]
                for (int coarseX = -24; coarseX <= 24; coarseX += 8) {
                    float2 candidate = float2((float)coarseX, (float)coarseY);
                    float cost = MotionCost(uv, candidate, texel, currentLuma);
                    if (cost < bestCost) {
                        bestCost = cost;
                        motionPixels = candidate;
                    }
                }
            }

            float2 coarseMotion = motionPixels;
            float2 stepFourMotion = coarseMotion;
            [unroll]
            for (int refineY = -1; refineY <= 1; ++refineY) {
                [unroll]
                for (int refineX = -1; refineX <= 1; ++refineX) {
                    float2 candidate = clamp(
                        coarseMotion + float2((float)refineX, (float)refineY) * 4.0,
                        float2(-24.0, -24.0), float2(24.0, 24.0));
                    float cost = MotionCost(uv, candidate, texel, currentLuma);
                    if (cost < bestCost) {
                        bestCost = cost;
                        stepFourMotion = candidate;
                    }
                }
            }
            float2 refinedMotion = stepFourMotion;
            [unroll]
            for (int fineY = -1; fineY <= 1; ++fineY) {
                [unroll]
                for (int fineX = -1; fineX <= 1; ++fineX) {
                    float2 candidate = clamp(
                        stepFourMotion + float2((float)fineX, (float)fineY) * 2.0,
                        float2(-24.0, -24.0), float2(24.0, 24.0));
                    float cost = MotionCost(uv, candidate, texel, currentLuma);
                    if (cost < bestCost) {
                        bestCost = cost;
                        refinedMotion = candidate;
                    }
                }
            }
            motionPixels = refinedMotion;

            float2 previousUv = saturate(uv - motionPixels * texel);
            float3 previousCenter = tex_prev.Sample(linearSampler, previousUv).rgb;
            float previousLuma = Luma(previousCenter);
            float3 currentLeft = tex_curr.Sample(linearSampler, uv - float2(texel.x, 0.0)).rgb;
            float3 currentRight = tex_curr.Sample(linearSampler, uv + float2(texel.x, 0.0)).rgb;
            float3 currentTop = tex_curr.Sample(linearSampler, uv - float2(0.0, texel.y)).rgb;
            float3 currentBottom = tex_curr.Sample(linearSampler, uv + float2(0.0, texel.y)).rgb;
            float3 previousLeft = tex_prev.Sample(linearSampler, previousUv - float2(texel.x, 0.0)).rgb;
            float3 previousRight = tex_prev.Sample(linearSampler, previousUv + float2(texel.x, 0.0)).rgb;
            float3 previousTop = tex_prev.Sample(linearSampler, previousUv - float2(0.0, texel.y)).rgb;
            float3 previousBottom = tex_prev.Sample(linearSampler, previousUv + float2(0.0, texel.y)).rgb;
            float gradientError = abs(
                Luma(previousRight - previousLeft) - Luma(currentRight - currentLeft))
                + abs(Luma(previousBottom - previousTop) - Luma(currentBottom - currentTop));
            float matchError = max(bestCost / 0.08,
                max(abs(previousLuma - currentLuma) / 0.08, gradientError / 0.20));
            float currentFrameWeight = smoothstep(0.65, 1.35, matchError);
            float4 interpolated = InterpolatedSample(uv, motionPixels, texel, alpha);
            float4 freshFrame = tex_curr.Sample(linearSampler, uv);
            center = lerp(interpolated, freshFrame, currentFrameWeight);
            if (currentFrameWeight > 0.55) {
                motionPixels = float2(0.0, 0.0);
            }
        }
    }
    if (frame_gen_active == 0 || alpha >= 0.999) {
        center = tex_curr.Sample(linearSampler, uv);
    }
    float3 result = center.rgb;
    if (mode != 0 && sharpness > 0.0) {
        float3 north = (frame_gen_active != 0 && alpha < 0.999)
            ? InterpolatedSample(uv + float2(0.0, -texel.y), motionPixels, texel, alpha).rgb
            : tex_curr.Sample(linearSampler, uv + float2(0.0, -texel.y)).rgb;
        float3 south = (frame_gen_active != 0 && alpha < 0.999)
            ? InterpolatedSample(uv + float2(0.0, texel.y), motionPixels, texel, alpha).rgb
            : tex_curr.Sample(linearSampler, uv + float2(0.0, texel.y)).rgb;
        float3 west = (frame_gen_active != 0 && alpha < 0.999)
            ? InterpolatedSample(uv + float2(-texel.x, 0.0), motionPixels, texel, alpha).rgb
            : tex_curr.Sample(linearSampler, uv + float2(-texel.x, 0.0)).rgb;
        float3 east = (frame_gen_active != 0 && alpha < 0.999)
            ? InterpolatedSample(uv + float2(texel.x, 0.0), motionPixels, texel, alpha).rgb
            : tex_curr.Sample(linearSampler, uv + float2(texel.x, 0.0)).rgb;
        float3 average = (north + south + west + east) * 0.25;
        float3 localMin = min(center.rgb, min(min(north, south), min(west, east)));
        float3 localMax = max(center.rgb, max(max(north, south), max(west, east)));
        float contrast = max(localMax.r - localMin.r, max(localMax.g - localMin.g, localMax.b - localMin.b));
        float adaptiveStrength = sharpness * saturate(1.0 - contrast * 1.5);
        result = center.rgb + (center.rgb - average) * adaptiveStrength;
    }
    result = DrawHud(result, input.uv * outputSize);
    return float4(saturate(result), center.a);
}
"#;

const OVERLAY_CLASS: windows::core::PCWSTR = w!("ScaleDeckOverlayWindow");

#[derive(Clone, Debug)]
pub struct CaptureTarget {
    pub hwnd: isize,
    pub title: String,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct OverlayConfig {
    pub target_hwnd: isize,
    pub mode: u32,
    pub sharpness: f32,
    pub keep_aspect_ratio: bool,
    pub fps_limit: u32,
    pub vsync: bool,
    pub frame_gen: bool,
    pub show_hud: bool,
    pub allow_recording: bool,
}

struct WindowSearch {
    windows: Vec<CaptureTarget>,
}

unsafe extern "system" fn find_capture_window(hwnd: HWND, state: LPARAM) -> BOOL {
    let search = &mut *(state.0 as *mut WindowSearch);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let length = GetWindowTextLengthW(hwnd);
    if length <= 0 {
        return BOOL(1);
    }
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return BOOL(1);
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 100 || height <= 100 {
        return BOOL(1);
    }
    let mut class_buffer = [0u16; 256];
    let class_len = GetClassNameW(hwnd, &mut class_buffer);
    if class_len > 0 {
        let class_name = String::from_utf16_lossy(&class_buffer[..class_len as usize]);
        if class_name == "Progman" || class_name == "WorkerW" || class_name == "Shell_TrayWnd" {
            return BOOL(1);
        }
    }
    let mut title_buffer = vec![0u16; length as usize + 1];
    let copied = GetWindowTextW(hwnd, &mut title_buffer);
    if copied <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&title_buffer[..copied as usize]);
    if title.trim().is_empty() || title.contains("ScaleDeck") {
        return BOOL(1);
    }
    search.windows.push(CaptureTarget {
        hwnd: hwnd.0 as isize,
        title,
        width,
        height,
    });
    BOOL(1)
}

pub fn enumerate_windows() -> Vec<CaptureTarget> {
    unsafe {
        let mut search = WindowSearch {
            windows: Vec::new(),
        };
        let _ = EnumWindows(
            Some(find_capture_window),
            LPARAM(&mut search as *mut WindowSearch as isize),
        );
        search
            .windows
            .sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        search.windows
    }
}

unsafe extern "system" fn overlay_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

unsafe fn create_capture_item(hwnd: HWND) -> windows::core::Result<GraphicsCaptureItem> {
    let factory: IGraphicsCaptureItemInterop = RoGetActivationFactory(&HSTRING::from(
        "Windows.Graphics.Capture.GraphicsCaptureItem",
    ))?;
    factory.CreateForWindow(hwnd)
}

unsafe fn compile_shader(
    source: &str,
    entry_point: PCSTR,
    target: PCSTR,
) -> windows::core::Result<Vec<u8>> {
    let mut bytecode: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let result = D3DCompile(
        source.as_ptr().cast(),
        source.len(),
        PCSTR::null(),
        None,
        None,
        entry_point,
        target,
        0,
        0,
        &mut bytecode,
        Some(&mut errors),
    );
    if let Err(error) = result {
        if let Some(messages) = errors {
            let bytes = std::slice::from_raw_parts(
                messages.GetBufferPointer() as *const u8,
                messages.GetBufferSize(),
            );
            eprintln!("HLSL compiler: {}", String::from_utf8_lossy(bytes));
        }
        return Err(error);
    }
    let bytecode = bytecode.ok_or_else(|| {
        windows::core::Error::new(
            windows::core::HRESULT(0x80004005u32 as i32),
            "D3DCompile returned no shader bytecode",
        )
    })?;
    let bytes = std::slice::from_raw_parts(
        bytecode.GetBufferPointer() as *const u8,
        bytecode.GetBufferSize(),
    );
    Ok(bytes.to_vec())
}

#[repr(C)]
struct ShaderParams {
    mode: u32,
    sharpness: f32,
    keep_aspect_ratio: u32,
    frame_gen_active: u32,
    blend_factor: f32,
    padding: f32,
    source_size: [f32; 2],
    output_size: [f32; 2],
    padding2: [f32; 2],
    input_fps: f32,
    output_fps: f32,
    show_hud: u32,
    hud_mode: u32,
}

struct Graphics {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    parameter_buffer: ID3D11Buffer,
    prev_texture: Option<ID3D11Texture2D>,
    curr_texture: Option<ID3D11Texture2D>,
    prev_srv: Option<ID3D11ShaderResourceView>,
    curr_srv: Option<ID3D11ShaderResourceView>,
    source_desc: Option<D3D11_TEXTURE2D_DESC>,
    captured_frames: u64,
    last_capture_at: Option<Instant>,
    capture_interval: Option<Duration>,
    last_present_at: Option<Instant>,
    output_interval: Option<Duration>,
    width: u32,
    height: u32,
    config: OverlayConfig,
    tearing_supported: bool,
}

impl Graphics {
    unsafe fn new(hwnd: HWND, config: OverlayConfig) -> windows::core::Result<Self> {
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device: ID3D11Device = device.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No D3D11 device",
            )
        })?;
        let context: ID3D11DeviceContext = context.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No D3D11 context",
            )
        })?;
        let dxgi_device: IDXGIDevice = device.cast()?;
        let adapter = dxgi_device.GetAdapter()?;
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        let factory5: Option<IDXGIFactory5> = factory.cast().ok();
        let mut tearing_supported = false;
        if let Some(factory5) = factory5 {
            let mut allow_tearing = BOOL(0);
            tearing_supported = factory5
                .CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    &mut allow_tearing as *mut BOOL as *mut c_void,
                    std::mem::size_of::<BOOL>() as u32,
                )
                .is_ok()
                && allow_tearing.as_bool();
        }
        let (width, height) = monitor_size(HWND(config.target_hwnd as *mut c_void))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: if tearing_supported {
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
            } else {
                0
            },
            ..Default::default()
        };
        let swap_chain = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)?;
        let back_buffer: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
        let mut rtv = None;
        device.CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))?;
        let rtv = rtv.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No render target view",
            )
        })?;

        let vs = compile_shader(FULLSCREEN_SHADER, s!("VSMain"), s!("vs_5_0"))?;
        let ps = compile_shader(FULLSCREEN_SHADER, s!("PSMain"), s!("ps_5_0"))?;
        let mut vertex_shader = None;
        device.CreateVertexShader(&vs, None, Some(&mut vertex_shader))?;
        let vertex_shader = vertex_shader.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No vertex shader",
            )
        })?;
        let mut pixel_shader = None;
        device.CreatePixelShader(&ps, None, Some(&mut pixel_shader))?;
        let pixel_shader = pixel_shader.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No pixel shader",
            )
        })?;
        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
        let sampler = sampler.ok_or_else(|| {
            windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32), "No sampler")
        })?;
        let parameter_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<ShaderParams>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut parameter_buffer = None;
        device.CreateBuffer(&parameter_desc, None, Some(&mut parameter_buffer))?;
        let parameter_buffer = parameter_buffer.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No shader parameter buffer",
            )
        })?;
        Ok(Self {
            device,
            context,
            swap_chain,
            rtv: Some(rtv),
            vertex_shader,
            pixel_shader,
            sampler,
            parameter_buffer,
            prev_texture: None,
            curr_texture: None,
            prev_srv: None,
            curr_srv: None,
            source_desc: None,
            captured_frames: 0,
            last_capture_at: None,
            capture_interval: None,
            last_present_at: None,
            output_interval: None,
            width,
            height,
            config,
            tearing_supported,
        })
    }

    unsafe fn resize_if_needed(&mut self, hwnd: HWND) -> windows::core::Result<()> {
        let (client_width, client_height) = client_size(hwnd)?;
        if client_width == 0
            || client_height == 0
            || (client_width == self.width && client_height == self.height)
        {
            return Ok(());
        }
        self.context
            .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        drop(self.rtv.take());
        self.swap_chain.ResizeBuffers(
            0,
            client_width,
            client_height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
        )?;
        let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
        let mut new_rtv = None;
        self.device
            .CreateRenderTargetView(&back_buffer, None, Some(&mut new_rtv))?;
        self.rtv = Some(new_rtv.ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "No resized render target view",
            )
        })?);
        self.width = client_width;
        self.height = client_height;
        Ok(())
    }

    unsafe fn update_capture(
        &mut self,
        source: &ID3D11Texture2D,
        captured_at: Instant,
    ) -> windows::core::Result<()> {
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        source.GetDesc(&mut source_desc);
        if source_desc.Width == 0
            || source_desc.Height == 0
            || source_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || source_desc.SampleDesc.Count != 1
        {
            return Ok(());
        }
        let recreate = self.source_desc.map_or(true, |current| {
            current.Width != source_desc.Width
                || current.Height != source_desc.Height
                || current.Format != source_desc.Format
                || current.MipLevels != source_desc.MipLevels
                || current.ArraySize != source_desc.ArraySize
                || current.SampleDesc != source_desc.SampleDesc
                || current.Usage != source_desc.Usage
                || current.BindFlags != source_desc.BindFlags
                || current.MiscFlags != source_desc.MiscFlags
        });
        if recreate {
            let destination_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                ..source_desc
            };
            let mut texture = None;
            self.device
                .CreateTexture2D(&destination_desc, None, Some(&mut texture))?;
            let texture = texture.ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80004005u32 as i32),
                    "No intermediate texture",
                )
            })?;
            let mut previous_texture = None;
            self.device
                .CreateTexture2D(&destination_desc, None, Some(&mut previous_texture))?;
            let previous_texture = previous_texture.ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80004005u32 as i32),
                    "No previous frame texture",
                )
            })?;
            let mut current_view = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut current_view))?;
            let current_view = current_view.ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80004005u32 as i32),
                    "No current texture view",
                )
            })?;
            let mut previous_view = None;
            self.device.CreateShaderResourceView(
                &previous_texture,
                None,
                Some(&mut previous_view),
            )?;
            let previous_view = previous_view.ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80004005u32 as i32),
                    "No previous texture view",
                )
            })?;
            self.context.PSSetShaderResources(0, None);
            self.context.CopyResource(&texture, source);
            self.context.CopyResource(&previous_texture, source);
            self.prev_texture = Some(previous_texture);
            self.curr_texture = Some(texture);
            self.prev_srv = Some(previous_view);
            self.curr_srv = Some(current_view);
            self.source_desc = Some(source_desc);
            self.captured_frames = 1;
            self.capture_interval = None;
        } else {
            let previous_texture = self.prev_texture.as_ref().ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80004005u32 as i32),
                    "Previous frame texture is unavailable",
                )
            })?;
            let current_texture = self.curr_texture.as_ref().ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80004005u32 as i32),
                    "Current frame texture is unavailable",
                )
            })?;
            self.context.PSSetShaderResources(0, None);
            self.context.CopyResource(previous_texture, current_texture);
            self.context.CopyResource(current_texture, source);
            self.captured_frames = self.captured_frames.saturating_add(1);
            if let Some(previous_capture) = self.last_capture_at {
                let observed = captured_at
                    .saturating_duration_since(previous_capture)
                    .clamp(Duration::from_millis(1), Duration::from_secs(1));
                self.capture_interval = Some(match self.capture_interval {
                    Some(smoothed) => smoothed.mul_f64(0.8) + observed.mul_f64(0.2),
                    None => observed,
                });
            }
        }
        self.last_capture_at = Some(captured_at);
        Ok(())
    }

    unsafe fn present_frame(&mut self, blend_factor: f32) -> windows::core::Result<()> {
        let presented_at = Instant::now();
        if let Some(previous_present) = self.last_present_at {
            let observed = presented_at
                .saturating_duration_since(previous_present)
                .clamp(Duration::from_millis(1), Duration::from_secs(1));
            self.output_interval = Some(match self.output_interval {
                Some(smoothed) => smoothed.mul_f64(0.8) + observed.mul_f64(0.2),
                None => observed,
            });
        }
        self.last_present_at = Some(presented_at);
        let previous_texture = self.prev_texture.as_ref().ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "Previous frame texture is unavailable",
            )
        })?;
        let current_texture = self.curr_texture.as_ref().ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "Current frame texture is unavailable",
            )
        })?;
        let previous_view = self.prev_srv.as_ref().ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "Previous frame view is unavailable",
            )
        })?;
        let current_view = self.curr_srv.as_ref().ok_or_else(|| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "Current frame view is unavailable",
            )
        })?;
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        current_texture.GetDesc(&mut source_desc);
        let mut previous_desc = D3D11_TEXTURE2D_DESC::default();
        previous_texture.GetDesc(&mut previous_desc);
        if source_desc.Width != previous_desc.Width
            || source_desc.Height != previous_desc.Height
            || source_desc.Format != previous_desc.Format
            || source_desc.SampleDesc != previous_desc.SampleDesc
            || source_desc.MipLevels != previous_desc.MipLevels
            || source_desc.ArraySize != previous_desc.ArraySize
        {
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                "Previous and current frame textures do not match",
            ));
        }
        let rtv = self.rtv.as_ref();
        if let Some(rtv) = rtv {
            let frame_gen_active =
                self.config.frame_gen && self.captured_frames >= 2 && blend_factor < 0.999;
            let params = ShaderParams {
                mode: self.config.mode,
                sharpness: self.config.sharpness.clamp(0.0, 1.0),
                keep_aspect_ratio: u32::from(self.config.keep_aspect_ratio),
                frame_gen_active: u32::from(frame_gen_active),
                blend_factor: if frame_gen_active {
                    blend_factor.clamp(0.0, 1.0)
                } else {
                    1.0
                },
                padding: 0.0,
                source_size: [source_desc.Width as f32, source_desc.Height as f32],
                output_size: [self.width as f32, self.height as f32],
                padding2: [0.0, 0.0],
                input_fps: self
                    .capture_interval
                    .map(|interval| (1.0 / interval.as_secs_f64()) as f32)
                    .unwrap_or(0.0),
                output_fps: self
                    .output_interval
                    .map(|interval| (1.0 / interval.as_secs_f64()) as f32)
                    .unwrap_or(0.0),
                show_hud: u32::from(self.config.show_hud),
                hud_mode: u32::from(self.config.frame_gen),
            };
            self.context.UpdateSubresource(
                &self.parameter_buffer,
                0,
                None,
                &params as *const ShaderParams as *const c_void,
                0,
                0,
            );
            let render_targets = [Some(rtv.clone())];
            self.context
                .OMSetRenderTargets(Some(&render_targets), None::<&ID3D11DepthStencilView>);
            self.context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            self.context.IASetInputLayout(None::<&ID3D11InputLayout>);
            self.context.IASetVertexBuffers(0, 0, None, None, None);
            self.context
                .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vertex_shader, None);
            self.context.PSSetShader(&self.pixel_shader, None);
            self.context.PSSetShaderResources(
                0,
                Some(&[Some(previous_view.clone()), Some(current_view.clone())]),
            );
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.parameter_buffer.clone())]));
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, None);
            let allow_tearing = !self.config.vsync
                && (self.config.fps_limit == 0 || self.config.fps_limit > 100)
                && self.tearing_supported;
            let (sync_interval, present_flags) = if self.config.vsync {
                (1, DXGI_PRESENT(0))
            } else if allow_tearing {
                (0, DXGI_PRESENT_ALLOW_TEARING)
            } else {
                (0, DXGI_PRESENT(0))
            };
            self.swap_chain.Present(sync_interval, present_flags).ok()?;
        }
        Ok(())
    }
}

unsafe fn client_size(hwnd: HWND) -> windows::core::Result<(u32, u32)> {
    let mut rect = RECT::default();
    windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect)?;
    Ok((
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    ))
}

unsafe fn monitor_size(target: HWND) -> windows::core::Result<(u32, u32)> {
    let monitor = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO::default();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return Err(windows::core::Error::from_win32());
    }
    Ok((
        (info.rcMonitor.right - info.rcMonitor.left).max(1) as u32,
        (info.rcMonitor.bottom - info.rcMonitor.top).max(1) as u32,
    ))
}

struct WindowCapture {
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: IDirect3DDevice,
    pool_size: SizeInt32,
}

impl WindowCapture {
    unsafe fn new(
        item: GraphicsCaptureItem,
        d3d_device: &ID3D11Device,
    ) -> windows::core::Result<Self> {
        let pool_size = item.Size()?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?;
        let device: IDirect3DDevice = inspectable.cast()?;
        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            3,
            pool_size,
        )?;
        let session = frame_pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 0 });
        session.StartCapture()?;
        Ok(Self {
            _item: item,
            frame_pool,
            session,
            device,
            pool_size,
        })
    }

    unsafe fn take_latest_frame(&mut self) -> windows::core::Result<Option<ID3D11Texture2D>> {
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        loop {
            match self.frame_pool.TryGetNextFrame() {
                Ok(frame) => latest = Some(frame),
                Err(error)
                    if error.code().0 == 0
                        || error.code().0 == 0x80004005u32 as i32
                        || error.code().0 == 0x8000000Au32 as i32 =>
                {
                    break
                }
                Err(error) => return Err(error),
            }
        }
        let Some(frame) = latest else { return Ok(None) };
        let content_size = frame.ContentSize()?;
        if content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != self.pool_size.Width
                || content_size.Height != self.pool_size.Height)
        {
            let _ = frame.Close();
            self.frame_pool.Recreate(
                &self.device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                3,
                content_size,
            )?;
            self.pool_size = content_size;
            return Ok(None);
        }
        let surface = frame.Surface()?;
        let dxgi_access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let texture: ID3D11Texture2D = dxgi_access.GetInterface()?;
        frame.Close()?;
        Ok(Some(texture))
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

struct WinRtApartment;
impl Drop for WinRtApartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

pub fn run_overlay(config: OverlayConfig, stop: &AtomicBool) -> Result<(), String> {
    unsafe {
        RoInitialize(RO_INIT_SINGLETHREADED).map_err(|error| error.to_string())?;
        let _winrt = WinRtApartment;
        run_overlay_inner(config, stop, Instant::now()).map_err(|error| error.to_string())
    }
}

unsafe fn run_overlay_inner(
    config: OverlayConfig,
    stop: &AtomicBool,
    overlay_started_at: Instant,
) -> windows::core::Result<()> {
    let module: HMODULE = GetModuleHandleW(None)?;
    let instance = HINSTANCE(module.0);
    let class = WNDCLASSW {
        hInstance: instance,
        lpszClassName: OVERLAY_CLASS,
        lpfnWndProc: Some(overlay_window_proc),
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return Err(windows::core::Error::from_win32());
    }
    let target = HWND(config.target_hwnd as *mut c_void);
    let result = (|| {
        let monitor = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
        let mut monitor_info = MONITORINFO::default();
        monitor_info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !GetMonitorInfoW(monitor, &mut monitor_info).as_bool() {
            return Err(windows::core::Error::from_win32());
        }
        let left = monitor_info.rcMonitor.left;
        let top = monitor_info.rcMonitor.top;
        let width = monitor_info.rcMonitor.right - left;
        let height = monitor_info.rcMonitor.bottom - top;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW,
            OVERLAY_CLASS,
            w!("ScaleDeck Overlay"),
            WS_POPUP | WS_VISIBLE,
            left,
            top,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;
        let overlay_result = (|| {
            if !config.allow_recording {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            let mut graphics = Graphics::new(hwnd, config)?;
            let item = create_capture_item(target)?;
            let mut capture = WindowCapture::new(item, &graphics.device)?;
            let mut subframe_index = 0u32;
            let mut message = MSG::default();
            let interval = if config.fps_limit > 0 {
                Some(Duration::from_secs_f64(1.0 / config.fps_limit as f64))
            } else {
                None
            };
            let loop_result = (|| {
                loop {
                    if STOP_REQUESTED.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if overlay_started_at.elapsed() >= Duration::from_millis(500) {
                        let f10_down = GetAsyncKeyState(VK_F10.0 as i32) < 0;
                        let combo_down = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0
                            && GetAsyncKeyState(VK_MENU.0 as i32) < 0
                            && GetAsyncKeyState(0x53) < 0;
                        if f10_down || combo_down {
                            STOP_REQUESTED.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    let frame_start = Instant::now();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).into() {
                        if message.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                            stop.store(true, Ordering::Relaxed);
                            break;
                        }
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    if STOP_REQUESTED.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                        break;
                    }
                    graphics.resize_if_needed(hwnd)?;

                    let captured_frame = capture.take_latest_frame()?;
                    let new_frame_arrived = captured_frame.is_some();
                    if let Some(texture) = captured_frame.as_ref() {
                        graphics.update_capture(texture, frame_start)?;
                    }

                    if config.frame_gen && new_frame_arrived && graphics.captured_frames >= 2 {
                        subframe_index = 0;
                        graphics.present_frame(0.5)?;
                        subframe_index = 1;
                    } else if graphics.captured_frames > 0 {
                        if config.frame_gen {
                            if new_frame_arrived {
                                subframe_index = 1;
                            } else {
                                subframe_index = subframe_index.saturating_add(1).min(2);
                            }
                        }
                        graphics.present_frame(1.0)?;
                    }

                    let render_interval = interval.unwrap_or_else(|| {
                        if config.frame_gen {
                            graphics
                                .capture_interval
                                .map(|capture_interval| {
                                    capture_interval.div_f64(2.0).max(Duration::from_millis(1))
                                })
                                .unwrap_or(Duration::from_millis(1))
                        } else {
                            Duration::ZERO
                        }
                    });
                    if !render_interval.is_zero() {
                        let remaining = render_interval.saturating_sub(frame_start.elapsed());
                        if remaining > Duration::from_micros(1500) {
                            std::thread::sleep(remaining - Duration::from_micros(1500));
                        }
                        while frame_start.elapsed() < render_interval
                            && !STOP_REQUESTED.load(Ordering::Relaxed)
                            && !stop.load(Ordering::Relaxed)
                        {
                            std::hint::spin_loop();
                        }
                    }
                }
                Ok(())
            })();
            drop(capture);
            drop(graphics);
            loop_result
        })();
        let _ = DestroyWindow(hwnd);
        if IsWindow(Some(target)).as_bool() {
            let _ = SetForegroundWindow(target);
        }
        overlay_result
    })();
    let _ = UnregisterClassW(OVERLAY_CLASS, Some(instance));
    result
}
