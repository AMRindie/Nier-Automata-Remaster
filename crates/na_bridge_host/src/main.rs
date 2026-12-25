//! A stand-in for the game, to test `na_bridge` without launching it.
//!
//! It does what NieR:Automata does at the API level: `CreateDXGIFactory`,
//! `D3D11CreateDevice`, `IDXGIFactory::CreateSwapChain`, then clear and
//! `Present` every frame, with a `ResizeBuffers` halfway through. The bridge
//! DLL is loaded first, as the game's import table would load it.
//!
//! After presenting, it reads its own back buffer and checks two pixels: one
//! inside the bridge's overlay panel (must NOT be the clear colour) and one
//! far from it (must be exactly the clear colour). It does that at both sizes,
//! and once while minimized, when the bridge must leave the frame alone. The
//! panel is there because the host's settings file says so; late in the run
//! the file is rewritten to say otherwise, and the panel must go.
//!
//! It also tests the mods' textures the way the game would trigger them: a
//! throwaway mods folder holds two mods that replace the same one of the
//! textures it creates, and a throwaway pack replaces another. It binds them
//! and asks D3D11 what is actually bound, then turns the first mod off and
//! both off by rewriting the load order, and asks again.
//!
//! It creates a "shadow atlas" the way the game does and draws into one
//! quarter of it, to check that the bridge enlarges the textures and scales
//! the viewport and scissor rectangle while they're bound, and only then.
//!
//! It stands in for the game's sun shadow pass over two frames: a 368-byte
//! constant buffer written by `Map` with two cascades' matrices, then a draw
//! into the atlas's second tile with a constant buffer at vertex-shader slot
//! 5. The bridge should work out a cascade of its own, draw into the fourth
//! tile with it, tell the shaders about it from the second frame on, and
//! leave the host's state as it found it.
//!
//! After the triangle it makes a "scene copy" draw the way the game does,
//! with the scene colour, a linear depth texture holding a 40 cm step, and
//! camera constants bound. The bridge is told that draw's shader is its cue
//! for ambient occlusion, so its four passes should run first, darken the
//! scene beside the step and nowhere else, and leave the host's own draw
//! exactly as it set it up.
//!
//! And every frame it draws one triangle into an offscreen HDR target with a
//! depth buffer, so that there is a pass for the bridge's frame trace to
//! find. Late in the run it asks for a trace and reads what was written. The
//! throwaway pack also replaces the triangle's pixel shader, so the colour
//! the trace reports is the replacement's, not the host's.
//!
//! Last, if the real game's archives are on this machine, it checks the
//! remake view from end to end. It draws one real model through a depth
//! pre-pass, a shadow pass and a colour pass, as the game draws its world,
//! with a flat red standing in for the game's lighting, and expects the
//! bridge to recognise the model, load it from the archives, draw its own
//! picture of it, and have the host's colour pass take its pixels from that
//! picture in place of the red.
//!
//! It also works the bridge's in-game menu from the keyboard: F1 to open it
//! (its paper must cover the frame there), Enter to flip a switch (which
//! must reach the settings file), Escape to close it.
//!
//! ```text
//! na_bridge_host [path\to\na_bridge.dll]     exit code 0 = all checks passed
//! ```

use anyhow::{bail, Context, Result};
use na_archive::{dat, GameData};
use na_formats::dds::{Format, Texture};
use na_formats::wmb::group_streams;
use na_formats::identify::content_hash;
use na_formats::replace::file_name;
use std::path::PathBuf;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_SRV_DIMENSION_TEXTURE2D, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11Buffer, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_VERTEX_BUFFER, D3D11_BUFFER_DESC,
    ID3D11DepthStencilState, ID3D11InputLayout, ID3D11RasterizerState, D3D11_COMPARISON_EQUAL, D3D11_COMPARISON_LESS_EQUAL, D3D11_CULL_NONE, D3D11_DEPTH_STENCIL_DESC,
    D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_FILL_SOLID, D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA, D3D11_RASTERIZER_DESC,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CLEAR_DEPTH, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_SRV,
    D3D11_DEPTH_STENCIL_VIEW_DESC, D3D11_DEPTH_STENCIL_VIEW_DESC_0, D3D11_DSV_DIMENSION_TEXTURE2D, D3D11_TEX2D_DSV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_CPU_ACCESS_WRITE, D3D11_MAP_WRITE_DISCARD, D3D11_USAGE_DYNAMIC};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_BC1_UNORM_SRGB, DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT,
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_MODE_DESC,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory, IDXGIFactory, IDXGISwapChain, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, PeekMessageW, RegisterClassW, SetWindowPos, TranslateMessage, CW_USEDEFAULT, MSG,
    PM_REMOVE, SWP_NOMOVE, SWP_NOZORDER, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_ESCAPE, VK_F1, VK_F2, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_MINIMIZE, SW_RESTORE};

/// What the "game" draws: one flat colour, so anything else is the bridge's.
const CLEAR: [f32; 4] = [0.20, 0.40, 0.60, 1.0];
const CLEAR_BYTES: [u8; 3] = [51, 102, 153];
const FRAMES: u32 = 780;
/// When the remake view is checked (which takes as long as it takes).
const REMAKE_AT: u32 = 600;
/// When the settings file says the corner panel is off, when that is
/// checked, and when it says on again (well before the last check).
const PANEL_OFF_AT: u32 = 620;
const PANEL_OFF_CHECK_AT: u32 = 680;
/// When the menu is opened and worked, from the keyboard.
const MENU_AT: u32 = 700;
/// A point of the frame the open menu covers and the corner panel doesn't.
const INSIDE_MENU: (f32, f32) = (0.20, 0.50);
/// The menu's colours there: its paper, or the bar of one of its entries.
const MENU_COLOURS: [[u8; 3]; 2] = [[209, 205, 183], [180, 175, 154]];
/// The model the host stands in the world for that check (a tree), where,
/// and the way to its sun.
const WORLD_MODEL: &str = "bg/bg0055";
const WORLD_AT: [f32; 3] = [150.0, -20.0, 300.0];
const WORLD_SUN: [f32; 3] = [-0.42, 0.78, 0.46];
/// The size of the stand-in world's passes (not the window's: the game's
/// scene needn't be the size of its back buffer either).
const WORLD_SIZE: (u32, u32) = (960, 540);
/// Where the view is split for that part of the check: through the model.
const REMAKE_SPLIT: f32 = 0.75;
/// The stand-in world's shaders. `place` puts a vertex where the game's
/// vertex shaders would, from the same two buffers; `lit` is the "game's
/// lighting", a red that nothing of ours could be mistaken for.
const WORLD_SHADERS: &str = "
cbuffer SceneBuffer : register(b0) { row_major float4x4 g_View; row_major float4x4 g_Proj; row_major float4x4 g_ViewProjection; row_major float4x4 g_ViewInverse; };
cbuffer World : register(b11) { row_major float4x4 g_World; };
float4 place(float3 position : POSITION) : SV_Position { return mul(g_ViewProjection, mul(g_World, float4(position, 1))); }
float4 depth_only() : SV_Target { return 0.5; }
float4 lit() : SV_Target { return float4(4, 0, 0, 1); }
cbuffer Plane : register(b1) { float4 g_Plane; };
float4 plane(uint id : SV_VertexID) : SV_Position { return float4(float(id == 2) * 4 - 1, float(id == 1) * 4 - 1, g_Plane.x, 1); }
float4 behind() : SV_Target { return float4(0, 4, 0, 1); }
float4 in_front() : SV_Target { return float4(0, 0, 4, 1); }
";
/// `lit`'s red as the colour target stores it: 4.0 in 11 bits (exponent 17,
/// mantissa 0). `behind`'s green is the same in its own 11 bits, `in_front`'s
/// blue in its 10 (one bit less of mantissa).
const LIT_RED: u32 = 17 << 6;
const BEHIND_GREEN: u32 = 17 << 6;
const IN_FRONT_BLUE: u32 = 17 << 5;
/// The plane in front of the model covers a square this many pixels wide,
/// in the middle of the model.
const IN_FRONT_SIZE: u32 = 60;
/// What the host's depth pre-pass writes as "linear depth" (`depth_only`),
/// and what that target is cleared to.
const HOST_LINEAR: f32 = 0.5;
/// What the bridge needs from the repository for it: its index of the
/// game's geometry, and (to save building it) of the game's shared textures.
const GEOMETRY_INDEX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../pack/geometry_hashes.txt");
const TEXTURE_INDEX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/texture_index.txt");
const RESIZE_AT: u32 = 90;
const MINIMIZE_AT: u32 = 300;
const RESTORE_AT: u32 = 360;
/// When the frame trace is asked for, and when its output is read.
const TRACE_AT: u32 = 450;
const TRACE_CHECK_AT: u32 = 560;
/// The offscreen pass every frame draws: this big, in an HDR format.
const SCENE_SIZE: u32 = 256;
const SCENE_SHADERS: &str = "
float4 vs(uint id : SV_VertexID) : SV_Position { return float4(float(id == 2) * 4 - 1, float(id == 1) * 4 - 1, 0.5, 1); }
float4 ps() : SV_Target { return float4(0.125, 0.125, 0.125, 1); }
";
/// What the pack's replacement for `ps` draws instead.
const REPLACEMENT_SHADER: &str = "float4 main() : SV_Target { return float4(0.25, 1.0, 4.0, 1); }";
/// The host's stand-in for the game's scene copy: what's in slot 0, as is.
const COPY_SHADER: &str = "
Texture2D<float4> scene : register(t0);
float4 copy(float4 position : SV_Position) : SV_Target { return scene.Load(int3(position.xy, 0)); }
";
/// Where the bridge's own shaders are, to put in the throwaway pack.
const OUR_SHADERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../pack/shaders/ours");
/// The camera the depth texture is meant for: near, far - near, and the
/// tangents of half the field of view, as the game stores them.
const CAMERA: [f32; 8] = [0.1, 9999.9, 0.829, 0.466, 0.0, 0.0, 0.0, 0.0];
/// View depths, in metres, of the two halves of the depth texture: a 40 cm
/// step, near enough that the effect's one-metre radius covers plenty of
/// pixels (it fades out where it covers few).
const DEPTHS: (f32, f32) = (4.0, 3.6);
const SIZES: [(u32, u32); 2] = [(960, 540), (1280, 720)];
/// Centre of the bridge's panel and a point well clear of it, as frame fractions.
const INSIDE_PANEL: (f32, f32) = (0.10, 0.065);
const OUTSIDE_PANEL: (f32, f32) = (0.75, 0.75);

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(window, message, wparam, lparam)
}

fn main() -> Result<()> {
    let dll = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| {
        std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("na_bridge.dll"))).unwrap_or_else(|| "na_bridge.dll".into())
    });
    unsafe { run(&dll) }
}

/// Three 8x8 BC1 "game textures" (4 blocks each). Two mods replace the
/// first (named Special K's way), the pack the third (named ours).
const REPLACED_BLOCKS: [u8; 32] = [0x11; 32];
const UNTOUCHED_BLOCKS: [u8; 32] = [0x22; 32];
const PACK_BLOCKS: [u8; 32] = [0x33; 32];

/// An RGBA8 texture of `side` pixels with all its mips, as a `.dds` file.
fn plain_dds(side: u32) -> Vec<u8> {
    let mip_count = side.ilog2() + 1;
    let pixels: u32 = (0..mip_count).map(|mip| (side >> mip) * (side >> mip) * 4).sum();
    Texture { width: side, height: side, mip_count, layers: 1, cube: false, format: Format::Rgba8, srgb: false, data: vec![0x80; pixels as usize] }.to_dds()
}

/// Makes a throwaway mods folder: "Top" replaces [`REPLACED_BLOCKS`] with a
/// 16x16 texture, "Below" with a 32x32 one, both on, Top first. Points the
/// bridge at it.
fn make_mods() -> Result<PathBuf> {
    let mods = std::env::temp_dir().join(format!("na_bridge_host_mods_{}", std::process::id()));
    let level = na_formats::special_k::Level { bytes: &REPLACED_BLOCKS, pitch: 16 };
    let (crc, _) = na_formats::special_k::texture_hash(Format::Bc1, 8, 8, &[level]).context("hashing a texture")?;
    for (name, side) in [("Top", 16), ("Below", 32)] {
        std::fs::create_dir_all(mods.join(name).join("textures"))?;
        std::fs::write(mods.join(name).join("mod.json"), format!("{{ \"name\": \"{name}\" }}"))?;
        std::fs::write(mods.join(name).join("textures").join(format!("{crc:08X}.dds")), plain_dds(side))?;
    }
    std::fs::write(mods.join("load_order.txt"), "on Top\non Below\n")?;
    std::env::set_var("NA_BRIDGE_MODS", &mods);
    Ok(mods)
}

/// Makes a throwaway pack with a 4x4 RGBA8 replacement (full mip chain)
/// for [`PACK_BLOCKS`], and points the bridge at it.
fn make_pack() -> Result<PathBuf> {
    let pack = std::env::temp_dir().join(format!("na_bridge_host_pack_{}", std::process::id()));
    std::fs::create_dir_all(pack.join("textures"))?;
    std::fs::create_dir_all(pack.join("shaders"))?;
    let pixel_shader = unsafe { compile(s!("ps"), s!("ps_5_0"))? };
    std::fs::write(pack.join("shaders").join(format!("{:016x}_host.hlsl", content_hash(&pixel_shader))), REPLACEMENT_SHADER)?;
    // The bridge's ambient occlusion shaders, and which draw is its cue.
    std::fs::create_dir_all(pack.join("shaders").join("ours"))?;
    for file in std::fs::read_dir(OUR_SHADERS).context("the repository's pack/shaders/ours")?.flatten() {
        std::fs::copy(file.path(), pack.join("shaders").join("ours").join(file.file_name()))?;
    }
    let copy_shader = unsafe { compile_source(COPY_SHADER, s!("copy"), s!("ps_5_0"))? };
    std::env::set_var("NA_BRIDGE_AO_ANCHOR", format!("{:016x}", content_hash(&copy_shader)));
    std::fs::write(pack.join("textures").join(file_name(content_hash(&PACK_BLOCKS))), plain_dds(4))?;
    // For the remake view.
    for (from, to) in [(GEOMETRY_INDEX, "geometry_hashes.txt"), (TEXTURE_INDEX, "texture_index.txt")] {
        if std::path::Path::new(from).is_file() {
            std::fs::copy(from, pack.join(to))?;
        }
    }
    if let Some(data) = game_data() {
        std::env::set_var("NA_BRIDGE_DATA", data);
    }
    std::env::set_var("NA_BRIDGE_PACK", &pack);
    Ok(pack)
}

/// Creates one of the 8x8 BC1 textures and a view of it exactly as the game
/// does (immutable, pixels up front, view naming the format and mip count).
unsafe fn create_like_the_game(device: &ID3D11Device, blocks: &[u8; 32]) -> Result<ID3D11ShaderResourceView> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 8,
        Height: 8,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_BC1_UNORM_SRGB,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: blocks.as_ptr() as *const _, SysMemPitch: 16, SysMemSlicePitch: 32 };
    let mut texture: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)).context("CreateTexture2D")?;
    let texture = texture.context("no texture")?;
    let view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_BC1_UNORM_SRGB,
        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
    };
    let mut view: Option<ID3D11ShaderResourceView> = None;
    device.CreateShaderResourceView(&texture, Some(&view_desc), Some(&mut view)).context("CreateShaderResourceView")?;
    view.context("no view")
}

/// Binds `views` to the pixel shader as the game would, draws with them (a
/// mod's texture is made once a draw goes ahead with its original bound),
/// and asks D3D11 what is bound: each texture's size, mip count and format.
unsafe fn bound(context: &ID3D11DeviceContext, scene: &Scene, views: &[Option<ID3D11ShaderResourceView>]) -> Vec<(u32, u32, u32, i32)> {
    use windows::core::Interface;
    context.PSSetShaderResources(0, Some(views));
    // With shaders bound: a draw without them loses the device.
    scene.triangle(context);
    let mut got: Vec<Option<ID3D11ShaderResourceView>> = vec![None; views.len()];
    context.PSGetShaderResources(0, Some(&mut got));
    got.iter()
        .map(|view| {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            if let Some(texture) = view.as_ref().and_then(|v| v.GetResource().ok()).and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                texture.GetDesc(&mut desc);
            }
            (desc.Width, desc.Height, desc.MipLevels, desc.Format.0)
        })
        .collect()
}

/// Binds until what is bound in the first slot is `want`, for up to
/// `seconds` (the mods' textures are read on a thread of the bridge's, and
/// its folder looked at every two seconds).
unsafe fn bound_when(context: &ID3D11DeviceContext, scene: &Scene, views: &[Option<ID3D11ShaderResourceView>], want: (u32, u32, u32, i32), seconds: f32) -> Vec<(u32, u32, u32, i32)> {
    let started = std::time::Instant::now();
    loop {
        let got = bound(context, scene, views);
        if got[0] == want || started.elapsed().as_secs_f32() > seconds {
            return got;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The game's textures are created as asked, and the mods' put in their
/// place as they are bound: the first mod in the order that has one wins it,
/// a change of order is in force at once, and the pack's own replacements
/// come after every mod's.
unsafe fn check_textures(device: &ID3D11Device, context: &ID3D11DeviceContext, scene: &Scene, mods: &std::path::Path) -> Result<u32> {
    let views = [Some(create_like_the_game(device, &REPLACED_BLOCKS)?), Some(create_like_the_game(device, &UNTOUCHED_BLOCKS)?), Some(create_like_the_game(device, &PACK_BLOCKS)?)];
    let srgb = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB.0;
    let game = (8, 8, 1, DXGI_FORMAT_BC1_UNORM_SRGB.0);
    let mut failures = 0;
    let mut report = |name: &str, got: (u32, u32, u32, i32), want: (u32, u32, u32, i32)| {
        let pass = got == want;
        println!("{name}: {}x{}, {} mips, DXGI {}: {}", got.0, got.1, got.2, got.3, if pass { "PASS" } else { "FAIL" });
        failures += !pass as u32;
    };
    let got = bound_when(context, scene, &views, (16, 16, 5, srgb), 5.0);
    report("texture two mods have, as bound (the first mod's)", got[0], (16, 16, 5, srgb));
    report("texture no mod has, as bound", got[1], game);
    report("texture only the pack has, as bound", got[2], (4, 4, 3, srgb));
    // The first mod turned off, as the menu would, by the order's file.
    std::fs::write(mods.join("load_order.txt"), "off Top\non Below\n")?;
    let got = bound_when(context, scene, &views, (32, 32, 6, srgb), 6.0);
    report("the same with the first mod turned off (the second's)", got[0], (32, 32, 6, srgb));
    std::fs::write(mods.join("load_order.txt"), "off Top\noff Below\n")?;
    let got = bound_when(context, scene, &views, game, 6.0);
    report("the same with both off (the game's own)", got[0], game);
    context.PSSetShaderResources(0, Some(&[None, None, None]));
    Ok(failures)
}

unsafe fn compile(entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Result<Vec<u8>> {
    compile_source(SCENE_SHADERS, entry, target)
}

unsafe fn compile_source(source: &str, entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Result<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    D3DCompile(source.as_ptr() as *const _, source.len(), None, None, None, entry, target, 0, 0, &mut code, None)
        .context("compiling the host's shader")?;
    let code = code.context("no bytecode")?;
    Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
}

/// What the host draws each frame besides clearing its back buffer.
struct Scene {
    target: ID3D11RenderTargetView,
    depth: ID3D11DepthStencilView,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    /// For the scene copy: the colour as an input, where the copy goes, the
    /// copy's shader, the linear depth and the camera constants.
    colour: ID3D11ShaderResourceView,
    copy_target: ID3D11RenderTargetView,
    copy: ID3D11PixelShader,
    linear_depth: ID3D11ShaderResourceView,
    camera: ID3D11Buffer,
}

impl Scene {
    unsafe fn new(device: &ID3D11Device) -> Result<Scene> {
        let texture = |format: DXGI_FORMAT, bind: u32| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: SCENE_SIZE,
                Height: SCENE_SIZE,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            texture.context("no texture")
        };
        let colour = texture(DXGI_FORMAT_R11G11B10_FLOAT, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
        let depth_texture = texture(DXGI_FORMAT_D24_UNORM_S8_UINT, D3D11_BIND_DEPTH_STENCIL.0 as u32)?;
        let copied = texture(DXGI_FORMAT_R11G11B10_FLOAT, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
        // Linear depth as the game stores it, with a step down the middle.
        let stored = |metres: f32| (metres - CAMERA[0]) / CAMERA[1];
        let depths: Vec<f32> = (0..SCENE_SIZE * SCENE_SIZE).map(|i| stored(if i % SCENE_SIZE < SCENE_SIZE / 2 { DEPTHS.0 } else { DEPTHS.1 })).collect();
        let depth_desc = D3D11_TEXTURE2D_DESC {
            Width: SCENE_SIZE,
            Height: SCENE_SIZE,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let depth_data = D3D11_SUBRESOURCE_DATA { pSysMem: depths.as_ptr() as *const _, SysMemPitch: SCENE_SIZE * 4, SysMemSlicePitch: 0 };
        let mut linear = None;
        device.CreateTexture2D(&depth_desc, Some(&depth_data), Some(&mut linear))?;
        let camera_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of_val(&CAMERA) as u32,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let camera_data = D3D11_SUBRESOURCE_DATA { pSysMem: CAMERA.as_ptr() as *const _, ..Default::default() };
        let (mut colour_view, mut copy_target, mut copy, mut linear_depth, mut camera) = (None, None, None, None, None);
        device.CreateShaderResourceView(&colour, None, Some(&mut colour_view))?;
        device.CreateRenderTargetView(&copied, None, Some(&mut copy_target))?;
        device.CreatePixelShader(&compile_source(COPY_SHADER, s!("copy"), s!("ps_5_0"))?, None, Some(&mut copy))?;
        device.CreateShaderResourceView(&linear.context("no depth texture")?, None, Some(&mut linear_depth))?;
        device.CreateBuffer(&camera_desc, Some(&camera_data), Some(&mut camera))?;
        let (mut target, mut depth, mut vertex, mut pixel) = (None, None, None, None);
        device.CreateRenderTargetView(&colour, None, Some(&mut target))?;
        device.CreateDepthStencilView(&depth_texture, None, Some(&mut depth))?;
        device.CreateVertexShader(&compile(s!("vs"), s!("vs_5_0"))?, None, Some(&mut vertex))?;
        device.CreatePixelShader(&compile(s!("ps"), s!("ps_5_0"))?, None, Some(&mut pixel))?;
        Ok(Scene {
            target: target.context("no target view")?,
            depth: depth.context("no depth view")?,
            vertex: vertex.context("no vertex shader")?,
            pixel: pixel.context("no pixel shader")?,
            colour: colour_view.context("no colour view")?,
            copy_target: copy_target.context("no copy target")?,
            copy: copy.context("no copy shader")?,
            linear_depth: linear_depth.context("no depth view")?,
            camera: camera.context("no camera buffer")?,
        })
    }

    /// The triangle, drawn with whatever textures are bound.
    unsafe fn triangle(&self, context: &ID3D11DeviceContext) {
        context.OMSetRenderTargets(Some(&[Some(self.target.clone())]), &self.depth);
        context.ClearDepthStencilView(&self.depth, D3D11_CLEAR_DEPTH.0 as u32, 1.0, 0);
        let viewport = D3D11_VIEWPORT { Width: SCENE_SIZE as f32, Height: SCENE_SIZE as f32, MaxDepth: 1.0, ..Default::default() };
        context.RSSetViewports(Some(&[viewport]));
        context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.VSSetShader(&self.vertex, None);
        context.PSSetShader(&self.pixel, None);
        context.Draw(3, 0);
        context.OMSetRenderTargets(None, None);
    }

    unsafe fn draw(&self, context: &ID3D11DeviceContext) {
        self.triangle(context);

        // The scene copy, with everything bound that the game has bound at
        // its own: the bridge's cue for ambient occlusion.
        context.OMSetRenderTargets(Some(&[Some(self.copy_target.clone())]), None);
        context.PSSetShader(&self.copy, None);
        context.PSSetShaderResources(0, Some(&[Some(self.colour.clone())]));
        context.PSSetShaderResources(13, Some(&[Some(self.linear_depth.clone())]));
        context.PSSetConstantBuffers(13, Some(&[Some(self.camera.clone())]));
        context.Draw(3, 0);
        context.PSSetShaderResources(0, Some(&[None]));
        context.PSSetShaderResources(13, Some(&[None]));
        context.OMSetRenderTargets(None, None);
    }
}

/// Creates the sun shadow atlas as the game does (2048x2048: a typeless
/// depth texture that can also be sampled, and an R32F colour target), binds
/// it with a cascade's viewport, and reports what D3D11 actually has.
/// The bridge is asked for a 2x atlas, so: 4096x4096 textures, and a viewport
/// and scissor rectangle twice what was asked for while the atlas is bound,
/// back to what was asked for once it isn't.
unsafe fn check_shadow_atlas(device: &ID3D11Device, context: &ID3D11DeviceContext, scene: &Scene) -> Result<u32> {
    let texture = |format: DXGI_FORMAT, bind: u32| -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 2048,
            Height: 2048,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        texture.context("no texture")
    };
    let depth = texture(DXGI_FORMAT_R32_TYPELESS, (D3D11_BIND_DEPTH_STENCIL.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
    let colour = texture(DXGI_FORMAT_R32_FLOAT, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
    let depth_desc = D3D11_DEPTH_STENCIL_VIEW_DESC {
        Format: DXGI_FORMAT_D32_FLOAT,
        ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2D,
        Flags: 0,
        Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_DSV { MipSlice: 0 } },
    };
    let (mut depth_view, mut colour_view) = (None, None);
    device.CreateDepthStencilView(&depth, Some(&depth_desc), Some(&mut depth_view))?;
    device.CreateRenderTargetView(&colour, None, Some(&mut colour_view))?;
    let (depth_view, colour_view): (ID3D11DepthStencilView, ID3D11RenderTargetView) = (depth_view.context("no view")?, colour_view.context("no view")?);

    let viewport_now = || {
        let (mut count, mut viewport) = (1u32, [D3D11_VIEWPORT::default(); 1]);
        context.RSGetViewports(&mut count, Some(viewport.as_mut_ptr()));
        (viewport[0].TopLeftX, viewport[0].TopLeftY, viewport[0].Width, viewport[0].Height)
    };
    let scissor_now = || {
        let (mut count, mut rect) = (1u32, [RECT::default(); 1]);
        context.RSGetScissorRects(&mut count, Some(rect.as_mut_ptr()));
        (rect[0].left, rect[0].top, rect[0].right, rect[0].bottom)
    };
    // The second cascade: the viewport is set first, then the target bound.
    let cascade = D3D11_VIEWPORT { TopLeftX: 1024.0, TopLeftY: 0.0, Width: 1024.0, Height: 1024.0, MinDepth: 0.0, MaxDepth: 1.0 };
    context.RSSetViewports(Some(&[cascade]));
    context.RSSetScissorRects(Some(&[RECT { left: 1024, top: 0, right: 2048, bottom: 1024 }]));
    context.OMSetRenderTargets(Some(&[Some(colour_view.clone())]), &depth_view);
    let (bound_viewport, bound_scissor) = (viewport_now(), scissor_now());
    // The third cascade: set while the atlas is already bound.
    context.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 1024.0, ..cascade }]));
    let next_viewport = viewport_now();
    // Something else becomes the target, with the cascade's viewport still set.
    context.OMSetRenderTargets(Some(&[Some(scene.target.clone())]), &scene.depth);
    let (after_viewport, after_scissor) = (viewport_now(), scissor_now());
    context.OMSetRenderTargets(None, None);

    let size = |t: &ID3D11Texture2D| {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        t.GetDesc(&mut desc);
        (desc.Width, desc.Height)
    };
    let checks = [
        ("both textures 4096x4096", size(&depth) == (4096, 4096) && size(&colour) == (4096, 4096)),
        ("viewport doubled once the atlas is bound", bound_viewport == (2048.0, 0.0, 2048.0, 2048.0)),
        ("scissor rectangle doubled with it", bound_scissor == (2048, 0, 4096, 2048)),
        ("a viewport set while bound is doubled", next_viewport == (0.0, 2048.0, 2048.0, 2048.0)),
        ("viewport and scissor as asked once it's unbound", after_viewport == (0.0, 1024.0, 1024.0, 1024.0) && after_scissor == (1024, 0, 2048, 1024)),
    ];
    let mut failures = 0;
    for (what, ok) in checks {
        println!("shadow atlas, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }
    if failures > 0 {
        println!("  textures {:?} {:?}; viewports {bound_viewport:?} {next_viewport:?} {after_viewport:?}; scissors {bound_scissor:?} {after_scissor:?}", size(&depth), size(&colour));
    }
    Ok(failures)
}

/// The frames the stand-in shadow pass is drawn in, and checked after.
const CASCADE_FRAMES: [u32; 2] = [20, 21];
/// The two cascades the host writes, as the game lays them out: metres
/// across, and their shifts in texels of a 1024-texel tile.
const CASCADE_SIZES: [f32; 2] = [41.4, 414.0];
const CASCADE_SHIFTS: [[f32; 2]; 2] = [[-37.0, 112.0], [-301.0, 77.0]];
const TEXEL: f32 = 2.0 / 1024.0;

/// What the host saw of one stand-in shadow pass.
struct ShadowPass {
    /// The fourth matrix and the per-cascade parameters, as the shaders
    /// would read them after the host's write.
    fourth: [f32; 16],
    parameters: [f32; 12],
    /// The red channel at the centre of each of the atlas's four tiles.
    tiles: [f32; 4],
    /// Whether the host's own state was as it left it after its draw.
    buffer_restored: bool,
    viewport: (f32, f32, f32, f32),
}

/// The stand-in for the game's sun shadow pass.
struct Cascades {
    shadow_buffer: ID3D11Buffer,
    caster_buffer: ID3D11Buffer,
    colour: ID3D11Texture2D,
    colour_view: ID3D11RenderTargetView,
    depth_view: ID3D11DepthStencilView,
    passes: Vec<ShadowPass>,
}

impl Cascades {
    unsafe fn new(device: &ID3D11Device) -> Result<Cascades> {
        let buffer = |bytes: u32| -> Result<ID3D11Buffer> {
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buffer = None;
            device.CreateBuffer(&desc, None, Some(&mut buffer))?;
            buffer.context("no buffer")
        };
        let texture = |format: DXGI_FORMAT, bind: u32| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 2048,
                Height: 2048,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            texture.context("no texture")
        };
        let depth = texture(DXGI_FORMAT_R32_TYPELESS, (D3D11_BIND_DEPTH_STENCIL.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
        let colour = texture(DXGI_FORMAT_R32_FLOAT, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
        let depth_desc = D3D11_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2D,
            Flags: 0,
            Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_DSV { MipSlice: 0 } },
        };
        let (mut depth_view, mut colour_view) = (None, None);
        device.CreateDepthStencilView(&depth, Some(&depth_desc), Some(&mut depth_view))?;
        device.CreateRenderTargetView(&colour, None, Some(&mut colour_view))?;
        Ok(Cascades {
            shadow_buffer: buffer(368)?,
            caster_buffer: buffer(128)?,
            colour,
            colour_view: colour_view.context("no view")?,
            depth_view: depth_view.context("no view")?,
            passes: Vec::new(),
        })
    }

    /// The matrix of the host's cascade `index`: x and z across, y in depth.
    fn matrix(index: usize) -> [f32; 16] {
        let (scale, shift) = (2.0 / CASCADE_SIZES[index], CASCADE_SHIFTS[index]);
        [scale, 0.0, 0.0, shift[0] * TEXEL, 0.0, 0.0, scale, shift[1] * TEXEL, 0.0, 0.001, 0.0, 0.5, 0.0, 0.0, 0.0, 1.0]
    }

    /// One frame of it: writes the shadow buffer as the game does, draws
    /// into the atlas's second tile, and notes what came of it.
    unsafe fn frame(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext, scene: &Scene) -> Result<()> {
        // The buffer: per-cascade parameters, the light's view, four matrices.
        let mut floats = [0f32; 92];
        floats[..12].copy_from_slice(&[30.0, 300.0, 300.0, 300.0, 9e-5, 3e-5, 5e-5, 5e-5, 4.88e-4, 2.44e-4, 2.44e-4, 2.44e-4]);
        floats[12..28].copy_from_slice(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, -1000.0, 0.0, 0.0, 0.0, 1.0]);
        floats[28..44].copy_from_slice(&Self::matrix(0));
        floats[44..60].copy_from_slice(&Self::matrix(1));
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&self.shadow_buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        std::ptr::copy_nonoverlapping(floats.as_ptr(), mapped.pData as *mut f32, floats.len());
        context.Unmap(&self.shadow_buffer, 0);

        // What a shader would now read from it.
        let staging_desc = D3D11_BUFFER_DESC { ByteWidth: 368, Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Default::default() };
        let mut staging = None;
        device.CreateBuffer(&staging_desc, None, Some(&mut staging))?;
        let staging = staging.context("no staging buffer")?;
        context.CopyResource(&staging, &self.shadow_buffer);
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let read = std::slice::from_raw_parts(mapped.pData as *const f32, 92).to_vec();
        context.Unmap(&staging, 0);

        // The pass: the second cascade's tile, the casters' buffer in slot 5.
        if self.passes.is_empty() {
            context.ClearRenderTargetView(&self.colour_view, &[0.0; 4]);
            context.ClearDepthStencilView(&self.depth_view, D3D11_CLEAR_DEPTH.0 as u32, 1.0, 0);
        }
        context.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 1024.0, TopLeftY: 0.0, Width: 1024.0, Height: 1024.0, MinDepth: 0.0, MaxDepth: 1.0 }]));
        context.OMSetRenderTargets(Some(&[Some(self.colour_view.clone())]), &self.depth_view);
        context.VSSetConstantBuffers(5, Some(&[Some(self.caster_buffer.clone())]));
        context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.VSSetShader(&scene.vertex, None);
        context.PSSetShader(&scene.pixel, None);
        context.Draw(3, 0);
        let mut bound: [Option<ID3D11Buffer>; 1] = Default::default();
        context.VSGetConstantBuffers(5, Some(&mut bound));
        let (mut count, mut viewport) = (1u32, [D3D11_VIEWPORT::default(); 1]);
        context.RSGetViewports(&mut count, Some(viewport.as_mut_ptr()));
        context.OMSetRenderTargets(None, None);

        // The centre of each tile of the colour target.
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        self.colour.GetDesc(&mut desc);
        let pixel_desc = D3D11_TEXTURE2D_DESC { Width: 1, Height: 1, Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc };
        let mut pixel = None;
        device.CreateTexture2D(&pixel_desc, None, Some(&mut pixel))?;
        let pixel = pixel.context("no staging texture")?;
        let mut tiles = [0f32; 4];
        for (tile, value) in tiles.iter_mut().enumerate() {
            let (x, y) = ((tile as u32 % 2) * desc.Width / 2 + desc.Width / 4, (tile as u32 / 2) * desc.Height / 2 + desc.Height / 4);
            context.CopySubresourceRegion(&pixel, 0, 0, 0, 0, &self.colour, 0, Some(&D3D11_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 }));
            context.Map(&pixel, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            *value = *(mapped.pData as *const f32);
            context.Unmap(&pixel, 0);
        }
        self.passes.push(ShadowPass {
            fourth: read[76..92].try_into().unwrap(),
            parameters: read[..12].try_into().unwrap(),
            tiles,
            buffer_restored: bound[0].as_ref() == Some(&self.caster_buffer),
            viewport: (viewport[0].TopLeftX, viewport[0].TopLeftY, viewport[0].Width, viewport[0].Height),
        });
        Ok(())
    }

    /// Writes the shadow buffer again with a light that looks along
    /// `-to_sun`: where the bridge learns the way to the sun from.
    unsafe fn write_sun(&self, context: &ID3D11DeviceContext, to_sun: [f32; 3]) -> Result<()> {
        let to_sun = unit(to_sun);
        let right = unit(cross([0.0, 1.0, 0.0], to_sun));
        let up = cross(to_sun, right);
        let mut floats = [0f32; 92];
        floats[..12].copy_from_slice(&[30.0, 300.0, 300.0, 300.0, 9e-5, 3e-5, 5e-5, 5e-5, 4.88e-4, 2.44e-4, 2.44e-4, 2.44e-4]);
        for (row, axis) in [right, up, to_sun].iter().enumerate() {
            floats[12 + row * 4..12 + row * 4 + 3].copy_from_slice(axis);
        }
        floats[27] = 1.0;
        floats[28..44].copy_from_slice(&Self::matrix(0));
        floats[44..60].copy_from_slice(&Self::matrix(1));
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&self.shadow_buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        std::ptr::copy_nonoverlapping(floats.as_ptr(), mapped.pData as *mut f32, floats.len());
        context.Unmap(&self.shadow_buffer, 0);
        Ok(())
    }

    /// The bridge's own cascade: drawn from the first frame, told to the
    /// shaders from the second, and the host's state left alone.
    fn check(&self) -> u32 {
        let (first, second) = (&self.passes[0], &self.passes[1]);
        let (game, ours) = (Self::matrix(1), second.fourth);
        // Where our cascade puts the centre of the game's first one.
        let centre = [-CASCADE_SHIFTS[0][0] * TEXEL / (2.0 / CASCADE_SIZES[0]), -CASCADE_SHIFTS[0][1] * TEXEL / (2.0 / CASCADE_SIZES[0])];
        let lands = [ours[0] * centre[0] + ours[3], ours[6] * centre[1] + ours[7]];
        let whole = |shift: f32| ((shift / TEXEL).round() - shift / TEXEL).abs() < 1e-2;
        let checks = [
            ("the game's draw landed in the second tile, the bridge's in the fourth, nothing elsewhere", first.tiles[1] > 0.1 && first.tiles[3] > 0.1 && first.tiles[0] == 0.0 && first.tiles[2] == 0.0),
            ("not told to the shaders in the frame it's first drawn", first.fourth == [0.0; 16]),
            ("told to them in the next: three times finer than the second cascade", (ours[0] / game[0] - 3.0).abs() < 1e-4 && (ours[6] / game[6] - 3.0).abs() < 1e-4 && ours[8..] == game[8..]),
            ("centred on the first cascade", lands[0].abs() < 0.01 && lands[1].abs() < 0.01),
            ("on whole texels", whole(ours[3]) && whole(ours[7])),
            (
                "with the second cascade's parameters, and a third of its depth bias",
                second.parameters[3] == second.parameters[1] && second.parameters[11] == second.parameters[9] && (second.parameters[7] * 3.0 / second.parameters[5] - 1.0).abs() < 1e-5,
            ),
            ("the host's buffer back in slot 5 after each draw", first.buffer_restored && second.buffer_restored),
            ("and its viewport back on the second tile", [first, second].iter().all(|p| p.viewport == (2048.0, 0.0, 2048.0, 2048.0))),
        ];
        let mut failures = 0;
        for (what, ok) in checks {
            println!("shadow cascade, {what}: {}", if ok { "PASS" } else { "FAIL" });
            failures += !ok as u32;
        }
        if failures > 0 {
            println!("  tiles {:?} then {:?}; fourth matrix {:?}; lands {lands:?}; viewports {:?} {:?}", first.tiles, second.tiles, ours, first.viewport, second.viewport);
        }
        failures
    }
}

/// The real game's archives, if this machine has them: the remake view is
/// checked only then. `NA_GAME_DATA` names them; the default is Steam's
/// usual place.
fn game_data() -> Option<PathBuf> {
    let dir = std::env::var_os("NA_GAME_DATA").map(PathBuf::from).unwrap_or_else(|| r"C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata\data".into());
    dir.is_dir().then_some(dir)
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(a: [f32; 3]) -> [f32; 3] {
    let length = dot(a, a).sqrt();
    [a[0] / length, a[1] / length, a[2] / length]
}

/// A stand-in for the game's world: one real model's geometry, drawn each
/// frame the way the game draws its world. A depth pre-pass, the sun's
/// shadow pass, then a colour pass with a "lighting" shader that paints
/// everything one flat red, each with the model's world matrix in a 64-byte
/// buffer at vertex-shader slot 11 and the camera's `SceneBuffer` at slot 0.
struct World {
    vertices: ID3D11Buffer,
    indices: ID3D11Buffer,
    stride: u32,
    /// How many indices the vertex group has: every batch in it is drawn.
    index_count: u32,
    world: ID3D11Buffer,
    camera: ID3D11Buffer,
    /// The model's bounding sphere, in its own space.
    centre: [f32; 3],
    radius: f32,
    layout: ID3D11InputLayout,
    vertex: ID3D11VertexShader,
    depth_only: ID3D11PixelShader,
    lit: ID3D11PixelShader,
    both_sides: ID3D11RasterizerState,
    /// The lit pass's depth test: only what the pre-pass drew, as the
    /// game's is.
    equal_depth: ID3D11DepthStencilState,
    /// What comes after the lit pass tests "this or nearer" and writes none.
    no_depth_write: ID3D11DepthStencilState,
    /// The two planes drawn over the scene afterwards, and the buffer that
    /// says how deep each lies.
    plane: ID3D11VertexShader,
    behind: ID3D11PixelShader,
    in_front: ID3D11PixelShader,
    plane_depth: ID3D11Buffer,
    linear_depth: ID3D11RenderTargetView,
    linear_texture: ID3D11Texture2D,
    /// A second pair like the depth pre-pass's, as the game keeps for a
    /// character's skin: the same size, a depth buffer of its own.
    side_linear: ID3D11RenderTargetView,
    side_depth: ID3D11DepthStencilView,
    depth: ID3D11DepthStencilView,
    colour: ID3D11RenderTargetView,
    colour_texture: ID3D11Texture2D,
}

/// What the scene ended up as, by who shaded each pixel.
#[derive(Debug, Default, Clone)]
struct Shaded {
    /// The host's flat red, left and right of [`REMAKE_SPLIT`].
    game: [u32; 2],
    /// Our picture: whatever is none of the host's own colours.
    ours: [u32; 2],
    /// The plane behind the model and the one in front of it.
    behind: u32,
    in_front: u32,
    /// Pixels of ours where the linear depth beside the scene isn't ours:
    /// still what the host cleared it to or wrote itself.
    ours_without_depth: u32,
    /// Which pixels are the host's red, and which ours.
    game_mask: Vec<bool>,
    ours_mask: Vec<bool>,
}

impl Shaded {
    fn game(&self) -> u32 {
        self.game[0] + self.game[1]
    }

    fn ours(&self) -> u32 {
        self.ours[0] + self.ours[1]
    }
}

impl World {
    unsafe fn new(device: &ID3D11Device, data: &std::path::Path) -> Result<World> {
        let game = GameData::open(data)?;
        let bundle = game.read(&format!("{WORLD_MODEL}.dtt"))?;
        let index = dat::Index::parse(&bundle)?;
        let entry = index.entries.iter().find(|e| e.extension.eq_ignore_ascii_case("wmb")).context("no model in the bundle")?;
        let file = index.bytes(&bundle, entry)?;
        let group = group_streams(file)?.into_iter().next().context("a model without geometry")?;

        // Exactly the bytes the game would upload: that is what the bridge
        // recognises the model by.
        let immutable = |bytes: &[u8], bind: u32| -> Result<ID3D11Buffer> {
            let desc = D3D11_BUFFER_DESC { ByteWidth: bytes.len() as u32, Usage: D3D11_USAGE_IMMUTABLE, BindFlags: bind, ..Default::default() };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr() as *const _, ..Default::default() };
            let mut buffer = None;
            device.CreateBuffer(&desc, Some(&data), Some(&mut buffer))?;
            buffer.context("no buffer")
        };
        let constants = |bytes: u32| -> Result<ID3D11Buffer> {
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buffer = None;
            device.CreateBuffer(&desc, None, Some(&mut buffer))?;
            buffer.context("no buffer")
        };
        // A vertex starts with its position.
        let vertex_bytes = &file[group.vertices.clone()];
        let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
        for vertex in vertex_bytes.chunks_exact(group.vertex_stride) {
            for axis in 0..3 {
                let v = f32::from_le_bytes(vertex[axis * 4..axis * 4 + 4].try_into().unwrap());
                (low[axis], high[axis]) = (low[axis].min(v), high[axis].max(v));
            }
        }
        let centre = [(low[0] + high[0]) / 2.0, (low[1] + high[1]) / 2.0, (low[2] + high[2]) / 2.0];
        let radius = (0..3).map(|axis| (high[axis] - low[axis]).powi(2)).sum::<f32>().sqrt() / 2.0;

        // The passes' targets: all one size, as the game's scene is.
        let texture = |format: DXGI_FORMAT, bind: u32| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: WORLD_SIZE.0,
                Height: WORLD_SIZE.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            texture.context("no texture")
        };
        let colour_texture = texture(DXGI_FORMAT_R11G11B10_FLOAT, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        let linear_texture = texture(DXGI_FORMAT_R32_FLOAT, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        let (mut linear_depth, mut depth, mut colour) = (None, None, None);
        device.CreateRenderTargetView(&linear_texture, None, Some(&mut linear_depth))?;
        let (mut side_linear, mut side_depth) = (None, None);
        device.CreateRenderTargetView(&texture(DXGI_FORMAT_R32_FLOAT, D3D11_BIND_RENDER_TARGET.0 as u32)?, None, Some(&mut side_linear))?;
        device.CreateDepthStencilView(&texture(DXGI_FORMAT_D24_UNORM_S8_UINT, D3D11_BIND_DEPTH_STENCIL.0 as u32)?, None, Some(&mut side_depth))?;
        device.CreateDepthStencilView(&texture(DXGI_FORMAT_D24_UNORM_S8_UINT, D3D11_BIND_DEPTH_STENCIL.0 as u32)?, None, Some(&mut depth))?;
        device.CreateRenderTargetView(&colour_texture, None, Some(&mut colour))?;

        let vertex_code = compile_source(WORLD_SHADERS, s!("place"), s!("vs_5_0"))?;
        let elements = [D3D11_INPUT_ELEMENT_DESC {
            SemanticName: s!("POSITION"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32B32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        }];
        let (mut layout, mut vertex, mut depth_only, mut lit, mut both_sides, mut no_depth_write) = (None, None, None, None, None, None);
        device.CreateInputLayout(&elements, &vertex_code, Some(&mut layout))?;
        device.CreateVertexShader(&vertex_code, None, Some(&mut vertex))?;
        device.CreatePixelShader(&compile_source(WORLD_SHADERS, s!("depth_only"), s!("ps_5_0"))?, None, Some(&mut depth_only))?;
        device.CreatePixelShader(&compile_source(WORLD_SHADERS, s!("lit"), s!("ps_5_0"))?, None, Some(&mut lit))?;
        // The model's winding isn't the host's business: draw both sides.
        let raster = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
        device.CreateRasterizerState(&raster, Some(&mut both_sides))?;
        // The lit pass draws only where the pre-pass's depth is its own, and
        // leaves it be; what follows tests "this or nearer".
        let depth_state = |test| D3D11_DEPTH_STENCIL_DESC { DepthEnable: true.into(), DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO, DepthFunc: test, ..Default::default() };
        let mut equal_depth = None;
        device.CreateDepthStencilState(&depth_state(D3D11_COMPARISON_EQUAL), Some(&mut equal_depth))?;
        device.CreateDepthStencilState(&depth_state(D3D11_COMPARISON_LESS_EQUAL), Some(&mut no_depth_write))?;
        let (mut plane, mut behind, mut in_front) = (None, None, None);
        device.CreateVertexShader(&compile_source(WORLD_SHADERS, s!("plane"), s!("vs_5_0"))?, None, Some(&mut plane))?;
        device.CreatePixelShader(&compile_source(WORLD_SHADERS, s!("behind"), s!("ps_5_0"))?, None, Some(&mut behind))?;
        device.CreatePixelShader(&compile_source(WORLD_SHADERS, s!("in_front"), s!("ps_5_0"))?, None, Some(&mut in_front))?;
        Ok(World {
            vertices: immutable(vertex_bytes, D3D11_BIND_VERTEX_BUFFER.0 as u32)?,
            indices: immutable(&file[group.indices.clone()], D3D11_BIND_INDEX_BUFFER.0 as u32)?,
            stride: group.vertex_stride as u32,
            index_count: group.index_count as u32,
            world: constants(64)?,
            camera: constants(256)?,
            centre,
            radius,
            layout: layout.context("no input layout")?,
            vertex: vertex.context("no vertex shader")?,
            depth_only: depth_only.context("no pixel shader")?,
            lit: lit.context("no pixel shader")?,
            both_sides: both_sides.context("no rasterizer state")?,
            equal_depth: equal_depth.context("no depth state")?,
            no_depth_write: no_depth_write.context("no depth state")?,
            plane: plane.context("no vertex shader")?,
            behind: behind.context("no pixel shader")?,
            in_front: in_front.context("no pixel shader")?,
            plane_depth: constants(16)?,
            linear_depth: linear_depth.context("no view")?,
            linear_texture,
            side_linear: side_linear.context("no view")?,
            side_depth: side_depth.context("no view")?,
            depth: depth.context("no view")?,
            colour: colour.context("no view")?,
            colour_texture,
        })
    }

    /// One frame of it. The model stands at [`WORLD_AT`]; the camera looks
    /// past it, so that it shows three quarters of the way across.
    unsafe fn draw(&self, context: &ID3D11DeviceContext, cascades: &Cascades) -> Result<()> {
        let write = |buffer: &ID3D11Buffer, floats: &[f32]| -> Result<()> {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(floats.as_ptr(), mapped.pData as *mut f32, floats.len());
            context.Unmap(buffer, 0);
            Ok(())
        };
        // Row-major, translation in the fourth column, as the game has them.
        write(&self.world, &[1.0, 0.0, 0.0, WORLD_AT[0], 0.0, 1.0, 0.0, WORLD_AT[1], 0.0, 0.0, 1.0, WORLD_AT[2], 0.0, 0.0, 0.0, 1.0])?;

        let aspect = WORLD_SIZE.0 as f32 / WORLD_SIZE.1 as f32;
        let target = [self.centre[0] + WORLD_AT[0], self.centre[1] + WORLD_AT[1], self.centre[2] + WORLD_AT[2]];
        let eye = [target[0], target[1] + 0.3 * self.radius, target[2] + 2.4 * self.radius];
        let f = 1.0 / 25f32.to_radians().tan();
        // Turned left by the angle that puts the model at +0.5 across.
        let turn = (0.5 * aspect / f).atan();
        let ahead = unit([target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]]);
        let aside = unit(cross(ahead, [0.0, 1.0, 0.0]));
        let forward = unit([0, 1, 2].map(|i| ahead[i] * turn.cos() - aside[i] * turn.sin()));
        let right = unit(cross(forward, [0.0, 1.0, 0.0]));
        let up = cross(right, forward);
        let back = [-forward[0], -forward[1], -forward[2]];
        let mut floats = [0f32; 64];
        for (row, axis) in [right, up, back].iter().enumerate() {
            floats[row * 4..row * 4 + 3].copy_from_slice(axis);
            floats[row * 4 + 3] = -dot(*axis, eye);
            // The inverse: the axes as columns, the eye as the fourth.
            for column in 0..3 {
                floats[48 + column * 4 + row] = axis[column];
            }
            floats[48 + row * 4 + 3] = eye[row];
        }
        (floats[15], floats[63]) = (1.0, 1.0);
        // Depth 0 at the near plane (0.1), 1 at the far (10,000).
        let projection = [f / aspect, 0.0, 0.0, 0.0, 0.0, f, 0.0, 0.0, 0.0, 0.0, -1.00001, -0.100001, 0.0, 0.0, -1.0, 0.0];
        floats[16..32].copy_from_slice(&projection);
        for row in 0..4 {
            for column in 0..4 {
                floats[32 + row * 4 + column] = (0..4).map(|k| projection[row * 4 + k] * floats[k * 4 + column]).sum();
            }
        }
        write(&self.camera, &floats)?;

        context.IASetInputLayout(&self.layout);
        context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.IASetVertexBuffers(0, 1, Some(&Some(self.vertices.clone())), Some(&self.stride), Some(&0));
        context.IASetIndexBuffer(&self.indices, DXGI_FORMAT_R32_UINT, 0);
        context.VSSetShader(&self.vertex, None);
        context.VSSetConstantBuffers(0, Some(&[Some(self.camera.clone())]));
        context.VSSetConstantBuffers(11, Some(&[Some(self.world.clone())]));
        context.RSSetState(&self.both_sides);
        let scene = D3D11_VIEWPORT { Width: WORLD_SIZE.0 as f32, Height: WORLD_SIZE.1 as f32, MaxDepth: 1.0, ..Default::default() };

        // The game binds its lit scene's targets once before anything is
        // drawn, and draws nothing there: that isn't its lit pass ending.
        context.OMSetRenderTargets(Some(&[Some(self.colour.clone())]), &self.depth);

        // The depth pre-pass.
        context.RSSetViewports(Some(&[scene]));
        context.ClearRenderTargetView(&self.linear_depth, &[1.0; 4]);
        context.ClearDepthStencilView(&self.depth, D3D11_CLEAR_DEPTH.0 as u32, 1.0, 0);
        context.OMSetRenderTargets(Some(&[Some(self.linear_depth.clone())]), &self.depth);
        context.PSSetShader(&self.depth_only, None);
        context.DrawIndexed(self.index_count, 0, 0);

        // A depth pass on the side, as the game makes for a character's
        // skin: targets like the pre-pass's, a depth buffer of its own. It
        // isn't the scene's, whatever it looks like.
        context.OMSetRenderTargets(Some(&[Some(self.side_linear.clone())]), &self.side_depth);

        // The sun's shadow pass: the same draw, into the atlas's first tile.
        context.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: 1024.0, Height: 1024.0, MaxDepth: 1.0, ..Default::default() }]));
        context.OMSetRenderTargets(Some(&[Some(cascades.colour_view.clone())]), &cascades.depth_view);
        context.DrawIndexed(self.index_count, 0, 0);

        // The lit pass: the "game's lighting" is one flat red, where the
        // pre-pass's depth is the model's own.
        context.RSSetViewports(Some(&[scene]));
        context.ClearRenderTargetView(&self.colour, &[0.0; 4]);
        context.OMSetRenderTargets(Some(&[Some(self.colour.clone())]), &self.depth);
        context.OMSetDepthStencilState(&self.equal_depth, 0);
        context.PSSetShader(&self.lit, None);
        context.DrawIndexed(self.index_count, 0, 0);
        // The lit pass is over: the game goes elsewhere for a moment.
        context.OMSetRenderTargets(None, None);

        // Then what the game draws over its scene, tested against the
        // scene's depth: here a plane well behind the model, everywhere,
        // and one in front of it, over a square in the middle of it. A
        // depth of z metres is 1.00001 - 0.100001 / z, by the projection.
        let depth_of = |metres: f32| 1.00001 - 0.100001 / metres;
        context.OMSetRenderTargets(Some(&[Some(self.colour.clone())]), &self.depth);
        context.OMSetDepthStencilState(&self.no_depth_write, 0);
        context.IASetInputLayout(None);
        context.VSSetShader(&self.plane, None);
        context.VSSetConstantBuffers(1, Some(&[Some(self.plane_depth.clone())]));
        write(&self.plane_depth, &[depth_of(4.0 * self.radius), 0.0, 0.0, 0.0])?;
        context.PSSetShader(&self.behind, None);
        context.Draw(3, 0);
        write(&self.plane_depth, &[depth_of(0.9 * self.radius), 0.0, 0.0, 0.0])?;
        let half = IN_FRONT_SIZE as f32 / 2.0;
        context.RSSetViewports(Some(&[D3D11_VIEWPORT {
            TopLeftX: 0.75 * WORLD_SIZE.0 as f32 - half,
            TopLeftY: 0.5 * WORLD_SIZE.1 as f32 - half,
            Width: IN_FRONT_SIZE as f32,
            Height: IN_FRONT_SIZE as f32,
            MaxDepth: 1.0,
            ..Default::default()
        }]));
        context.PSSetShader(&self.in_front, None);
        context.Draw(3, 0);

        // The rest of the host's frame expects none of this.
        context.OMSetRenderTargets(None, None);
        context.OMSetDepthStencilState(None, 0);
        context.RSSetState(None);
        context.IASetInputLayout(None);
        Ok(())
    }

    /// Reads the scene back and counts who shaded what.
    unsafe fn shaded(&self, device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Shaded> {
        let read = |texture: &ID3D11Texture2D| -> Result<Vec<u32>> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.context("no staging texture")?;
            context.CopyResource(&staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mut pixels = Vec::with_capacity((WORLD_SIZE.0 * WORLD_SIZE.1) as usize);
            for y in 0..WORLD_SIZE.1 {
                pixels.extend_from_slice(std::slice::from_raw_parts((mapped.pData as *const u8).add((y * mapped.RowPitch) as usize) as *const u32, WORLD_SIZE.0 as usize));
            }
            context.Unmap(&staging, 0);
            Ok(pixels)
        };
        let (colour, linear) = (read(&self.colour_texture)?, read(&self.linear_texture)?);
        let split = (REMAKE_SPLIT * WORLD_SIZE.0 as f32) as u32;
        let mut shaded = Shaded { game_mask: vec![false; colour.len()], ours_mask: vec![false; colour.len()], ..Default::default() };
        for (at, &packed) in colour.iter().enumerate() {
            // 11 bits of red, 11 of green, 10 of blue.
            let (red, green, blue) = (packed & 0x7ff, (packed >> 11) & 0x7ff, packed >> 22);
            let x = at as u32 % WORLD_SIZE.0;
            let side = (x > split) as usize;
            match (red, green, blue) {
                (0, 0, 0) => {}
                (0, BEHIND_GREEN, 0) => shaded.behind += 1,
                (0, 0, IN_FRONT_BLUE) => shaded.in_front += 1,
                // The split line's own few columns belong to neither side.
                _ if x.abs_diff(split) < 4 => {}
                (LIT_RED, 0, 0) => {
                    shaded.game[side] += 1;
                    shaded.game_mask[at] = true;
                }
                _ => {
                    shaded.ours[side] += 1;
                    shaded.ours_mask[at] = true;
                    // A model a few metres off, of the ten kilometres the
                    // host's camera sees.
                    let depth = f32::from_bits(linear[at]);
                    shaded.ours_without_depth += !(depth > 0.0 && depth < 0.02 && depth != HOST_LINEAR) as u32;
                }
            }
        }
        Ok(shaded)
    }
}

/// The remake view, end to end. The host draws a real model of the game's
/// through the game's three passes, with a flat red for lighting, then two
/// planes over it that test the depth buffer, and switches the view on. The
/// bridge should recognise the model, load it from the game's archives,
/// keep the host from drawing it, and put its own picture of it into the
/// host's scene with its depth: no red left, ours where the red was, the
/// plane behind still behind it and the one in front still in front. With
/// a split, red stays on the one side of it; with the view off again,
/// everywhere.
///
/// And levels of detail: the host draws the model in full, as the game does
/// from close by. Told to draw nothing finer than the third level, the view
/// draws that one; told to go back, and to take its time, it shows both for
/// a while, each through the holes of the other, and then the full model
/// exactly as before.
unsafe fn check_remake(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    swap_chain: &IDXGISwapChain,
    cascades: &Cascades,
    world: &World,
    dump: &std::path::Path,
    log: &std::path::Path,
) -> Result<u32> {
    let frame = || -> Result<()> {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        cascades.write_sun(context, WORLD_SUN)?;
        world.draw(context, cascades)?;
        let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
        let mut view = None;
        device.CreateRenderTargetView(&back, None, Some(&mut view))?;
        context.ClearRenderTargetView(&view.context("no view")?, &CLEAR);
        swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
        Ok(())
    };

    // Before the view is on: all the host's own.
    for _ in 0..10 {
        frame()?;
    }
    let before = world.shaded(device, context)?;

    std::fs::write(dump.join("remake.on"), "0")?;
    let started = std::time::Instant::now();
    let mut whole = Shaded::default();
    // The first run on a machine also builds its index of shared textures.
    while started.elapsed() < std::time::Duration::from_secs(300) && (whole.ours() == 0 || whole.game() > 0) {
        for _ in 0..10 {
            frame()?;
        }
        whole = world.shaded(device, context)?;
    }
    let waited = started.elapsed().as_secs_f32();

    let frames_for = |seconds: f32| -> Result<()> {
        let from = std::time::Instant::now();
        while from.elapsed().as_secs_f32() < seconds {
            frame()?;
        }
        Ok(())
    };
    std::fs::write(dump.join("remake.lod"), "low")?;
    frames_for(1.5)?;
    let coarse = world.shaded(device, context)?;
    std::fs::write(dump.join("capture.request"), "full")?;
    frames_for(1.0)?;
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let levels = text.lines().rev().find(|l| l.contains("remake view: levels of detail (")).unwrap_or("(nothing in the log)").to_owned();
    // Back to the game's choice over four seconds: two in, both show.
    std::fs::write(dump.join("remake.lod"), "high 4")?;
    frames_for(2.2)?;
    let halfway = world.shaded(device, context)?;
    frames_for(3.0)?;
    let fine = world.shaded(device, context)?;
    std::fs::remove_file(dump.join("remake.lod"))?;
    frames_for(0.6)?;

    std::fs::write(dump.join("remake.on"), format!("{REMAKE_SPLIT}"))?;
    for _ in 0..60 {
        frame()?;
    }
    let split = world.shaded(device, context)?;

    // A capture request has the view give its account of itself.
    std::fs::write(dump.join("capture.request"), "full")?;
    for _ in 0..60 {
        frame()?;
    }
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let account = text.lines().rev().find(|l| l.contains("remake view:") && l.contains(" for the camera")).unwrap_or("(nothing in the log)");
    let errors: Vec<&str> = text
        .lines()
        .filter(|l| {
            ["wgpu error", "can't be drawn", "panic", "matched no part", "remake view unavailable", "is left to the game", "TROUBLE"].iter().any(|bad| l.contains(bad))
        })
        .collect();

    std::fs::remove_file(dump.join("remake.on"))?;
    for _ in 0..60 {
        frame()?;
    }
    let after = world.shaded(device, context)?;

    // Ours cuts its leaves out of their cards, which the host's flat draw
    // doesn't: ours covers less, and next to nothing the host's didn't.
    let outside = whole.ours_mask.iter().zip(&before.game_mask).filter(|(ours, game)| **ours && !**game).count();
    let square = IN_FRONT_SIZE * IN_FRONT_SIZE;
    let differ = |a: &Shaded, b: &Shaded| a.ours_mask.iter().zip(&b.ours_mask).filter(|(a, b)| a != b).count();
    // "a / b / c / d" after `after`: counts by level of detail.
    let by_level = |after: &str| -> Option<[u32; 4]> {
        let rest = &levels[levels.find(after)? + after.len()..];
        let mut counts = rest.split(" / ").map(|n| n.trim().split(|c: char| !c.is_ascii_digit()).next().and_then(|digits| digits.parse::<u32>().ok()));
        Some([counts.next()??, counts.next()??, counts.next()??, counts.next()??])
    };
    let (drawn, asked) = (by_level("more than one, ").unwrap_or_default(), by_level("asked for ").unwrap_or_default());
    let apart = differ(&coarse, &whole);
    let checks = [
        ("the host's flat lighting is all there is before the view is on", before.game() > 2000 && before.ours() == 0),
        ("and the planes the host draws afterwards lie behind its model and in front of it", before.behind > 100_000 && before.in_front == square),
        ("with the view on, the host draws none of the model", whole.game() == 0),
        // Ours leans the tree a few centimetres in a wind of its own, which
        // the host's stands still in: a few pixels of it fall outside.
        ("and our picture of it is where the host's was", whole.ours() > before.game() / 2 && outside * 100 < whole.ours() as usize),
        ("with its depth: the plane behind it is still behind it, the one in front still in front", whole.in_front == square && whole.behind > 100_000),
        ("and the host's linear depth is ours there too", whole.ours_without_depth == 0),
        (
            "told to draw nothing finer than the third level of detail, it draws that in place of the full model the host draws",
            coarse.game() == 0 && coarse.ours() > before.game() / 4 && apart > 200 && levels.contains("(low)") && asked[0] > 0 && drawn == [0, 0, asked[0], 0],
        ),
        (
            "halfway through a slow change back, both levels show, each through the holes of the other",
            differ(&halfway, &coarse) > apart / 8 && differ(&halfway, &whole) > apart / 8 && halfway.game() == 0,
        ),
        // The tree has swayed since: a few hundred pixels of its outline,
        // against the thousands of two levels showing through each other.
        ("and when the change is over the picture is the full model's again", differ(&fine, &whole) * 4 < differ(&halfway, &whole) && fine.game() == 0),
        ("with a split, the host's lighting stays left of it", split.game[0] > 500 && split.ours[0] == 0),
        ("and ours is right of it", split.ours[1] > 500 && split.game[1] == 0),
        (
            "the view says it drew one model in one place, for the camera and for shadows",
            account.contains("1 models in 1 places for the camera, 1 in 1 for shadows (1 loaded, 0 loading, 0 unreadable"),
        ),
        ("nothing went wrong on the way", errors.is_empty()),
        ("the host's lighting is back once the view is off", after.game() == before.game() && after.ours() == 0),
    ];
    let brief = |shaded: &Shaded| format!("host {:?} ours {:?} behind {} in front {}", shaded.game, shaded.ours, shaded.behind, shaded.in_front);
    let mut failures = 0;
    for (what, ok) in checks {
        println!("remake view, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }
    println!(
        "  pixels shaded, left and right of the split: before {}; view on after {waited:.1} s {} ({outside} outside the host's, {} without our depth); split {}; off again {}",
        brief(&before),
        brief(&whole),
        whole.ours_without_depth,
        brief(&split),
        brief(&after)
    );
    println!(
        "  levels of detail: the coarse picture differs from the full one in {apart} pixels; halfway back, the picture differs from the coarse one in {} and from the full one in {}; afterwards, from the full one in {}",
        differ(&halfway, &coarse),
        differ(&halfway, &whole),
        differ(&fine, &whole)
    );
    println!("  {levels}");
    println!("  {account}");
    for error in errors {
        println!("  {error}");
    }
    Ok(failures)
}

/// Our presenter: with in-between frames asked for, the bridge's thread
/// puts frames on screen from a window of its own over the host's, and the
/// host's own `Present` is skipped. The host draws a colour of its own in
/// each phase, and the screen is read where the window is: the colour drawn
/// while the presenter is on reaches the screen only through it. Off again,
/// the host's own `Present` shows its frames.
unsafe fn check_presenter(device: &ID3D11Device, context: &ID3D11DeviceContext, swap_chain: &IDXGISwapChain, window: HWND, settings: &std::path::Path, dll: &std::path::Path, log: &std::path::Path) -> Result<u32> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    type ShownFn = unsafe extern "system" fn() -> u64;
    let wide: Vec<u16> = dll.to_string_lossy().encode_utf16().chain([0]).collect();
    let module = LoadLibraryW(PCWSTR(wide.as_ptr()))?;
    let Some(shown) = GetProcAddress(module, windows::core::s!("na_bridge_presenter_shown")) else {
        println!("presenter: not checked (the bridge has no test exports)");
        return Ok(0);
    };
    let shown: ShownFn = std::mem::transmute(shown);
    let _ = SetForegroundWindow(window);
    let frames = |count: u32, colour: [f32; 4]| -> Result<()> {
        for _ in 0..count {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&back, None, Some(&mut view))?;
            context.ClearRenderTargetView(&view.context("no view")?, &colour);
            swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
            // At 60 by a clock of its own, as the game keeps its pace: with
            // the presenter on, Present doesn't wait.
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        Ok(())
    };
    // What the screen shows three quarters of the way into the window,
    // away from the panel.
    let on_screen = || -> [u8; 3] {
        let mut rect = RECT::default();
        let _ = GetClientRect(window, &mut rect);
        let mut at = POINT { x: rect.right * 3 / 4, y: rect.bottom * 3 / 4 };
        let _ = ClientToScreen(window, &mut at);
        let dc = GetDC(None);
        let colour = GetPixel(dc, at.x, at.y).0;
        ReleaseDC(None, dc);
        [(colour & 0xff) as u8, ((colour >> 8) & 0xff) as u8, ((colour >> 16) & 0xff) as u8]
    };
    let like = |got: [u8; 3], want: [f32; 4]| got.iter().zip(want).all(|(&g, w)| g.abs_diff((w * 255.0).round() as u8) <= 3);
    let from = std::fs::metadata(log).map(|m| m.len() as usize).unwrap_or(0);
    let said = |text: &str| std::fs::read(log).ok().is_some_and(|bytes| String::from_utf8_lossy(&bytes[from.min(bytes.len())..]).contains(text));
    const BEFORE: [f32; 4] = [0.8, 0.2, 0.6, 1.0];
    const ON: [f32; 4] = [0.2, 0.7, 0.3, 1.0];
    const AFTER: [f32; 4] = [0.9, 0.6, 0.1, 1.0];

    frames(30, BEFORE)?;
    if GetForegroundWindow() != window {
        println!("presenter: not checked (the host's window couldn't be brought to the front, so the screen can't be read)");
        return Ok(0);
    }
    let before = (on_screen(), shown());
    std::fs::write(settings, "panel = on\nin_between_frames = blend\n")?;
    frames(60, ON)?;
    let started = said("presenter: on");
    let shown_at = shown();
    frames(120, ON)?;
    let on = (on_screen(), shown() - shown_at);
    std::fs::write(settings, "panel = on\n")?;
    frames(60, AFTER)?;
    let stopped = said("presenter: off;");
    let after = on_screen();
    let mut failures = 0;
    for (what, ok) in [
        ("off, the host's own Present shows its frame", like(before.0, BEFORE) && before.1 == 0),
        ("asked for, it starts", started),
        ("on, it shows frames (two seconds of the host's at 60 or more)", on.1 >= 100),
        ("and the screen has the frame the host drew while it was on", like(on.0, ON)),
        ("off again, it stops, and the host's Present shows its frame", stopped && like(after, AFTER)),
        ("and the bridge is still running (it didn't switch itself off)", !said("bridge disabled") && !said("failed")),
    ] {
        println!("presenter, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }
    if failures > 0 {
        println!("  screen {:?} {:?} {:?}; {} frames shown while on", before.0, on.0, after, on.1);
    }
    Ok(failures)
}

/// The menu, worked as someone playing would work it: F1 opens it over the
/// frame, Enter flips the entry it opens on (the new renderer's switch, on
/// by default), which must reach the settings file only once Apply changes
/// is chosen, and Escape closes it again. Then F2 opens the mods' menu (a
/// picture of it is saved in the dump folder as `mods_menu.png`), Enter
/// turns the first mod on, which must reach the load order only once Apply
/// changes is chosen, and F2 closes it. Keys only reach a program whose window
/// is in front, so if the host's can't be brought there (Windows doesn't
/// always allow it) this is skipped.
#[allow(clippy::too_many_arguments)]

/// The mods' code: a mod's script runs, its settings are put over the
/// player's, a mod with native code is held until that code is allowed,
/// then runs, and both stop when turned off.
#[allow(clippy::too_many_arguments)]
unsafe fn check_code(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    swap_chain: &IDXGISwapChain,
    window: HWND,
    mods: &std::path::Path,
    dll: &std::path::Path,
    log: &std::path::Path,
    dump: &std::path::Path,
    size: (u32, u32),
) -> Result<u32> {
    let frames = |count: u32| -> Result<()> {
        for _ in 0..count {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&back, None, Some(&mut view))?;
            context.ClearRenderTargetView(&view.context("no view")?, &CLEAR);
            swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    };
    let plugin = dll.with_file_name("example_plugin.dll");
    if !plugin.exists() {
        println!("mods' code: not checked (no {} beside the bridge: cargo build --release -p na_example_plugin)", plugin.display());
        return Ok(0);
    }
    std::fs::create_dir_all(mods.join("Script"))?;
    std::fs::write(mods.join("Script/mod.json"), r#"{ "name": "Script", "script": "main.lua" }"#)?;
    std::fs::write(mods.join("Script/main.lua"), "remaster.set_setting('fog_density', 3)
remaster.on('stop', function() remaster.log('told to stop') end)
")?;
    std::fs::create_dir_all(mods.join("Plugin"))?;
    std::fs::write(mods.join("Plugin/mod.json"), r#"{ "name": "Plugin", "native": "example_plugin.dll" }"#)?;
    std::fs::copy(&plugin, mods.join("Plugin/example_plugin.dll"))?;
    // What the log says from here on.
    let from = std::fs::metadata(log).map(|m| m.len() as usize).unwrap_or(0);
    let said = |text: &str| std::fs::read(log).ok().is_some_and(|bytes| String::from_utf8_lossy(&bytes[from.min(bytes.len())..]).contains(text));
    // Seen within `seconds` of frames: the folder is looked at every 2 s.
    let within = |seconds: u32, text: &str| -> Result<bool> {
        for _ in 0..seconds * 10 {
            if said(text) {
                return Ok(true);
            }
            frames(6)?;
        }
        Ok(said(text))
    };
    std::fs::write(mods.join("load_order.txt"), "on Script
on Plugin
off Top
off Below
")?;
    let script_started = within(6, "mod Script: started, script")?;
    let overridden = within(2, r#"settings put over the player's: [("fog_density", "3")]"#)?;
    let held = within(2, "Plugin (Plugin): on (held")?;
    let ran_unallowed = said("mod Plugin: started");
    // Pictures of the held mod's page and of the question its native code
    // asks, if keys can reach the window.
    if GetForegroundWindow() == window {
        let key = |key: VIRTUAL_KEY, up: bool| {
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, ..Default::default() } },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        };
        let press = |which: VIRTUAL_KEY| -> Result<()> {
            key(which, false);
            frames(4)?;
            key(which, true);
            frames(6)
        };
        let picture = |name: &str| -> Result<()> {
            let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.context("no staging texture")?;
            context.CopyResource(&staging, &back);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
            for y in 0..size.1 as usize {
                rgba.extend_from_slice(std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), size.0 as usize * 4));
            }
            context.Unmap(&staging, 0);
            let path = dump.join(name);
            image::save_buffer(&path, &rgba, size.0, size.1, image::ColorType::Rgba8)?;
            println!("mods' code: a picture in {}", path.display());
            Ok(())
        };
        press(VK_F2)?;
        picture("mods_code_list.png")?;
        press(windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN)?;
        press(windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT)?;
        picture("mods_code_page.png")?;
        press(VK_RETURN)?;
        picture("mods_code_question.png")?;
        press(VK_ESCAPE)?;
        press(VK_ESCAPE)?;
        press(VK_F2)?;
    }
    // Allowed as the menu would, for the file as it is.
    let mut allowed = na_mods::Allowed::default();
    allowed.0.insert("Plugin".into(), na_mods::native_hash(&mods.join("Plugin/example_plugin.dll")).context("hashing the plugin")?);
    allowed.write(mods)?;
    std::fs::write(mods.join("load_order.txt"), "on Script
on Plugin
off Top
off Below
# allowed
")?;
    let plugin_started = within(6, "mod Plugin: started, native code")? && within(2, "mod Plugin: started; level of detail is")?;
    std::fs::write(mods.join("load_order.txt"), "off Script
off Plugin
off Top
off Below
")?;
    let stopped = within(6, "mod Plugin: stopped after")? && within(2, "mod Script: told to stop")? && within(2, "settings put over the player's: []")?;
    let mut failures = 0;
    for (what, ok) in [
        ("a mod's script starts when the mod is turned on", script_started),
        ("and what it sets is put over the player's settings", overridden),
        ("a mod with native code that isn't allowed is held", held && !ran_unallowed),
        ("once allowed, its plugin starts and can read a setting", plugin_started),
        ("turned off, both stop and the settings are the player's again", stopped),
    ] {
        println!("mods' code, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }
    Ok(failures)
}

unsafe fn check_menu(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    swap_chain: &IDXGISwapChain,
    window: HWND,
    settings: &std::path::Path,
    mods: &std::path::Path,
    dump: &std::path::Path,
    size: (u32, u32),
) -> Result<u32> {
    let _ = SetForegroundWindow(window);
    let frames = |count: u32| -> Result<()> {
        for _ in 0..count {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&back, None, Some(&mut view))?;
            context.ClearRenderTargetView(&view.context("no view")?, &CLEAR);
            swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    };
    frames(10)?;
    if GetForegroundWindow() != window {
        println!("menu: not checked (the host's window couldn't be brought to the front, so no key would reach it)");
        return Ok(0);
    }
    let key = |key: VIRTUAL_KEY, up: bool| {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, ..Default::default() } },
        };
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    };
    // Held for a few frames: the bridge looks at the keys once a frame.
    let press = |which: VIRTUAL_KEY| -> Result<()> {
        key(which, false);
        frames(4)?;
        key(which, true);
        frames(6)
    };
    // The whole frame as presented, RGBA rows packed tight.
    let frame = || -> Result<Vec<u8>> {
        let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        back.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.context("no staging texture")?;
        context.CopyResource(&staging, &back);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for y in 0..size.1 as usize {
            rgba.extend_from_slice(std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), size.0 as usize * 4));
        }
        context.Unmap(&staging, 0);
        Ok(rgba)
    };
    let pixel = |at: (f32, f32)| -> Result<[u8; 3]> {
        let rgba = frame()?;
        let (x, y) = ((at.0 * size.0 as f32) as usize, (at.1 * size.1 as f32) as usize);
        let p = &rgba[(y * size.0 as usize + x) * 4..];
        Ok([p[0], p[1], p[2]])
    };
    let says = |text: &str| std::fs::read_to_string(settings).unwrap_or_default().contains(text);
    let like = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 12);

    let before = pixel(INSIDE_MENU)?;
    press(VK_F1)?;
    let open = pixel(INSIDE_MENU)?;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
    // Changes are staged until Apply, four entries up from the first
    // (round past Close, Restore defaults and Undo changes).
    press(VK_RETURN)?;
    let staged = !says("remake = off");
    for _ in 0..4 {
        press(VK_UP)?;
    }
    press(VK_RETURN)?;
    let switched_off = says("remake = off");
    // Back to the first entry (Apply and Undo mean nothing now: the choice
    // has moved on to Restore defaults), flipped back, applied.
    press(VK_DOWN)?;
    press(VK_DOWN)?;
    press(VK_RETURN)?;
    for _ in 0..4 {
        press(VK_UP)?;
    }
    press(VK_RETURN)?;
    let switched_on = says("remake = on");
    press(VK_ESCAPE)?;
    let closed = pixel(INSIDE_MENU)?;
    // The file is the host's again: the panel is wanted for the last check.
    std::fs::write(settings, "panel = on\n")?;

    // The mods' menu. The texture check left both mods off.
    press(VK_F2)?;
    let mods_open = pixel(INSIDE_MENU)?;
    let picture = dump.join("mods_menu.png");
    image::save_buffer(&picture, &frame()?, size.0, size.1, image::ColorType::Rgba8)?;
    let picture_named = |name: &str| -> Result<()> { Ok(image::save_buffer(dump.join(name), &frame()?, size.0, size.1, image::ColorType::Rgba8)?) };
    println!("mods menu: a picture of it in {}", picture.display());
    press(VK_RETURN)?;
    // Staged: Apply changes is under the two mods.
    let staged_mods = std::fs::read_to_string(mods.join("load_order.txt")).unwrap_or_default().contains("off Top");
    press(VK_DOWN)?;
    press(VK_DOWN)?;
    picture_named("mods_menu_staged.png")?;
    press(VK_RETURN)?;
    let order = std::fs::read_to_string(mods.join("load_order.txt")).unwrap_or_default();
    let turned_on = order.lines().any(|line| line.split_whitespace().collect::<Vec<_>>() == ["on", "Top"]);
    press(VK_F2)?;
    let mods_closed = pixel(INSIDE_MENU)?;

    let checks = [
        ("F1 opens it over the frame, in the game's menu colours", like(before, CLEAR_BYTES) && MENU_COLOURS.iter().any(|colour| like(open, *colour))),
        ("Enter flips the entry it opens on, and nothing is saved until Apply", staged),
        ("Apply changes saves it", switched_off),
        ("and it flips back, applied the same way", switched_on),
        ("Escape closes it, and the frame is the host's again", like(closed, CLEAR_BYTES)),
        ("F2 opens the mods' menu over the frame", MENU_COLOURS.iter().any(|colour| like(mods_open, *colour))),
        ("Enter turns the first mod on in the menu, and nothing is saved until Apply", staged_mods),
        ("Apply changes saves it to the load order", turned_on),
        ("F2 closes it again", like(mods_closed, CLEAR_BYTES)),
    ];
    let mut failures = 0;
    for (what, ok) in checks {
        println!("menu, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }
    if failures > 0 {
        println!("  pixel in the menu's place: before {before:?}, open {open:?}, closed {closed:?}; settings file: {:?}", std::fs::read_to_string(settings).unwrap_or_default());
    }
    Ok(failures)
}

/// A dump folder for the bridge, unless the caller already chose one.
fn dump_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("NA_BRIDGE_DUMP") {
        return Ok(dir.into());
    }
    let dir = std::env::temp_dir().join(format!("na_bridge_host_dump_{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    std::env::set_var("NA_BRIDGE_DUMP", &dir);
    Ok(dir)
}

/// Reads the newest frame trace under `dump` and checks that it describes
/// the host's one pass: its targets, its draw, its tagged shaders, and an
/// image of what it drew.
fn check_trace(dump: &std::path::Path, since: std::time::SystemTime) -> Result<u32> {
    // By when frame.txt was written, not the folder: a trace of the same
    // frame number as an earlier run's reuses that run's folder.
    let written = |e: &std::fs::DirEntry| std::fs::metadata(e.path().join("frame.txt")).and_then(|m| m.modified()).ok();
    let newest = std::fs::read_dir(dump)?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("trace_"))
        .filter(|e| written(e).is_some_and(|t| t >= since))
        .max_by_key(written);
    let Some(dir) = newest.map(|e| e.path()) else {
        println!("frame trace: no trace folder was written: FAIL");
        return Ok(1);
    };
    let text = std::fs::read_to_string(dir.join("frame.txt")).unwrap_or_default();
    let pass = text.lines().skip_while(|l| !l.starts_with("pass 0:")).take(6).collect::<Vec<_>>().join("\n");
    let image = dir.join("p000_rt0_T1.png");
    let checks = [
        ("one draw of 3 vertices at 256x256", pass.contains("pass 0: 1 draws, 3 vertices or indices, viewport 256x256")),
        ("the HDR target and the depth buffer", pass.contains("rt0=T1:RG11B10F(26)") && pass.contains("depth=T2:D24S8(45)")),
        ("both shaders tagged with a hash", pass.lines().any(|l| l.contains(" / ") && l.contains("x1") && !l.contains("- /") && !l.contains("/ -"))),
        ("the replacement shader named in place of the host's", pass.contains("/ ours:") && pass.contains("_host.hlsl x1")),
        ("the replacement's colour (0.25, 1, 4), not the host's", pass.contains("0.2500..0.2500") && pass.contains("1.0000..1.0000") && pass.contains("4.0000..4.0000")),
        ("an image of the target", image.is_file()),
    ];
    let mut failures = 0;
    for (what, ok) in checks {
        println!("frame trace, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }

    // Ambient occlusion: the four passes in order, then the host's copy.
    // A pass's lines run from its "pass N:" to the next blank line.
    let passes: Vec<&str> = text.split("\n\n").filter(|block| block.starts_with("pass ")).collect();
    let with = |shader: &str| passes.iter().position(|pass| pass.contains(shader));
    let (depth, occlusion, blur, apply) = (with("ours:ao_depth.hlsl"), with("ours:ao.hlsl"), with("ours:ao_blur.hlsl"), with("ours:ao_apply.hlsl"));
    let copy = passes.iter().rposition(|pass| pass.contains("rt0=") && !pass.contains("ours:"));
    // The first channel's "lowest..highest" from a pass's first image line.
    let range = |pass: Option<usize>| -> Option<(f32, f32)> {
        let line = passes[pass?].lines().find(|l| l.contains("-> rt0"))?;
        let (low, high) = line.split("channels ").nth(1)?.split(' ').next()?.split_once("..")?;
        Some((low.parse().ok()?, high.parse().ok()?))
    };
    let scene = range(apply);
    let checks = [
        (
            "its four passes ran, in order, before the host's copy",
            matches!((depth, occlusion, blur, apply, copy), (Some(z), Some(a), Some(b), Some(c), Some(d)) if z < a && a < b && b < c && c < d),
        ),
        ("at half the scene's size, then full size to apply", depth.is_some_and(|d| passes[d].contains("viewport 128x128")) && apply.is_some_and(|a| passes[a].contains("viewport 256x256"))),
        ("the scene is darker beside the depth step", scene.is_some_and(|(low, _)| low < 0.22)),
        ("and untouched away from it", scene.is_some_and(|(_, high)| (0.245..=0.2501).contains(&high))),
        ("the host's copy then drew what it was set up to", range(copy) == scene && copy.is_some_and(|c| !passes[c].contains("T1:RG11B10F(26)  depth"))),
    ];
    for (what, ok) in checks {
        println!("ambient occlusion, {what}: {}", if ok { "PASS" } else { "FAIL" });
        failures += !ok as u32;
    }
    if failures > 0 {
        println!("--- {}\n{text}", dir.join("frame.txt").display());
    }
    Ok(failures)
}

unsafe fn run(dll: &std::path::Path) -> Result<()> {
    // Before the bridge loads: it reads its pack and settings once.
    let pack = make_pack()?;
    let mods = make_mods()?;
    std::env::set_var("NA_BRIDGE_SHADOW_SCALE", "2");
    let dump = dump_dir()?;
    // The live settings: the bridge reads this file again whenever it is
    // written. The corner panel is off unless they say otherwise.
    let settings = std::env::temp_dir().join(format!("na_bridge_host_settings_{}.txt", std::process::id()));
    std::fs::write(&settings, "panel = on\n")?;
    std::env::set_var("NA_BRIDGE_SETTINGS", &settings);
    // The host reads the bridge's log, so it has to know where it is.
    let log = match std::env::var_os("NA_BRIDGE_LOG") {
        Some(path) => PathBuf::from(path),
        None => {
            let path = dump.join("na_bridge.log");
            std::env::set_var("NA_BRIDGE_LOG", &path);
            path
        }
    };
    let started = std::time::SystemTime::now();
    let wide: Vec<u16> = dll.to_string_lossy().encode_utf16().chain([0]).collect();
    LoadLibraryW(PCWSTR(wide.as_ptr())).with_context(|| format!("loading {}", dll.display()))?;
    println!("loaded {}", dll.display());
    // The game takes seconds to reach its first Present; give the bridge's
    // hook thread the same head start.
    std::thread::sleep(std::time::Duration::from_millis(1500));

    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance.into(), lpszClassName: w!("na_bridge_host"), ..Default::default() };
    RegisterClassW(&class);
    let window = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("na_bridge_host"),
        w!("na_bridge host (stand-in game)"),
        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        SIZES[0].0 as i32,
        SIZES[0].1 as i32,
        None,
        None,
        Some(instance.into()),
        None,
    )?;

    // Device and swap chain the way the game makes them.
    let factory: IDXGIFactory = CreateDXGIFactory()?;
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_FLAG(0),
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )?;
    let (device, context) = (device.context("no device")?, context.context("no context")?);
    let desc = DXGI_SWAP_CHAIN_DESC {
        BufferDesc: DXGI_MODE_DESC { Width: SIZES[0].0, Height: SIZES[0].1, Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..Default::default() },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        // As the game's: its sharpening pass writes the back buffer from a
        // compute shader.
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | windows::Win32::Graphics::Dxgi::DXGI_USAGE_UNORDERED_ACCESS,
        BufferCount: 1,
        OutputWindow: window,
        Windowed: true.into(),
        // SEQUENTIAL keeps the back buffer's contents after Present, which is
        // what lets this test read back what was actually presented.
        SwapEffect: DXGI_SWAP_EFFECT_SEQUENTIAL,
        Flags: 0,
    };
    let mut swap_chain: Option<IDXGISwapChain> = None;
    factory.CreateSwapChain(&device, &desc, &mut swap_chain).ok()?;
    let swap_chain = swap_chain.context("no swap chain")?;

    let mut size = SIZES[0];
    let scene = Scene::new(&device)?;
    let mut failures = check_textures(&device, &context, &scene, &mods)?;
    failures += check_shadow_atlas(&device, &context, &scene)?;
    let mut cascades = Cascades::new(&device)?;
    let world = match game_data() {
        Some(data) => Some(World::new(&device, &data).context("reading a model from the game's archives")?),
        None => None,
    };
    for frame in 0..FRAMES {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if frame == RESIZE_AT {
            size = SIZES[1];
            let _ = SetWindowPos(window, None, 0, 0, size.0 as i32, size.1 as i32, SWP_NOMOVE | SWP_NOZORDER);
            swap_chain
                .ResizeBuffers(1, size.0, size.1, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
                .context("ResizeBuffers (did the bridge keep a back-buffer reference?)")?;
            println!("resized to {}x{}", size.0, size.1);
        }
        if frame == MINIMIZE_AT {
            let _ = ShowWindow(window, SW_MINIMIZE);
            println!("minimized");
        }
        if frame == RESTORE_AT {
            let _ = ShowWindow(window, SW_RESTORE);
            println!("restored");
        }
        if CASCADE_FRAMES.contains(&frame) {
            cascades.frame(&device, &context, &scene)?;
        }
        if frame == CASCADE_FRAMES[1] + 1 {
            failures += cascades.check();
        }
        if frame == TRACE_AT {
            std::fs::write(dump.join("trace.request"), "")?;
        }
        if frame == TRACE_CHECK_AT {
            failures += check_trace(&dump, started)?;
        }
        if frame == REMAKE_AT {
            match &world {
                Some(world) => failures += check_remake(&device, &context, &swap_chain, &cascades, world, &dump, &log)?,
                None => println!("remake view: not checked (the game's archives aren't on this machine; NA_GAME_DATA names them)"),
            }
        }
        scene.draw(&context);
        {
            let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&back, None, Some(&mut view))?;
            context.ClearRenderTargetView(&view.context("no view")?, &CLEAR);
        }
        swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;

        // Well after each size's targets exist.
        if frame == RESIZE_AT - 20 || frame == FRAMES - 20 {
            failures += check(&device, &context, &swap_chain, size, true, "")?;
        }
        // The panel goes, and comes back, as the settings file says.
        if frame == PANEL_OFF_AT {
            std::fs::write(&settings, "panel = off\n")?;
        }
        if frame == MENU_AT {
            failures += check_menu(&device, &context, &swap_chain, window, &settings, &mods, &dump, size)?;
            failures += check_code(&device, &context, &swap_chain, window, &mods, &dll, &log, &dump, size)?;
            failures += check_presenter(&device, &context, &swap_chain, window, &settings, &dll, &log)?;
        }
        if frame == PANEL_OFF_CHECK_AT {
            failures += check(&device, &context, &swap_chain, size, false, ", the settings saying no panel")?;
            std::fs::write(&settings, "panel = on\n")?;
        }
        if frame == RESTORE_AT - 20 {
            failures += check(&device, &context, &swap_chain, size, false, " minimized")?;
        }
    }
    let _ = std::fs::remove_dir_all(&pack);
    let _ = std::fs::remove_dir_all(&mods);
    let _ = std::fs::remove_file(&settings);
    if failures > 0 {
        bail!("{failures} check(s) failed");
    }
    println!("all checks passed");
    Ok(())
}

/// Reads the presented back buffer and tests the two probe pixels.
/// `expect_overlay` is false while minimized, when the bridge should idle,
/// and while the settings switch the panel off; `when` says which, for the
/// line printed.
unsafe fn check(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    swap_chain: &IDXGISwapChain,
    size: (u32, u32),
    expect_overlay: bool,
    when: &str,
) -> Result<u32> {
    let back: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    back.GetDesc(&mut desc);
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&desc, None, Some(&mut staging))?;
    let staging = staging.context("no staging texture")?;
    context.CopyResource(&staging, &back);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    let pixel = |(fx, fy): (f32, f32)| -> [u8; 3] {
        let (x, y) = ((fx * size.0 as f32) as usize, (fy * size.1 as f32) as usize);
        let p = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize + x * 4);
        [*p, *p.add(1), *p.add(2)]
    };
    let (inside, outside) = (pixel(INSIDE_PANEL), pixel(OUTSIDE_PANEL));
    context.Unmap(&staging, 0);

    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 2);
    let overlay_drawn = !near(inside, CLEAR_BYTES);
    let game_untouched = near(outside, CLEAR_BYTES);
    let overlay_right = overlay_drawn == expect_overlay;
    println!(
        "{}x{}{}: panel pixel {inside:?} ({}: {}), far pixel {outside:?} ({})",
        size.0,
        size.1,
        when,
        if overlay_drawn { "overlay present" } else { "the clear colour" },
        if overlay_right { "PASS" } else { "FAIL" },
        if game_untouched { "game's colour intact: PASS" } else { "changed: FAIL" },
    );
    Ok(!overlay_right as u32 + !game_untouched as u32)
}
