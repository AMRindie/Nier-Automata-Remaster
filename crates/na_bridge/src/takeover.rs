//! Putting our picture into the game's frame.
//!
//! When the game's lit pass is over, [`crate::remake`] has our renderer draw
//! the frame, and [`Takeover::put`] writes it into what the game is drawing
//! into, with one full-screen draw on the game's own device:
//!
//! * our colour into the game's lit scene;
//! * our depth into the game's depth buffer, in the game's own terms, tested
//!   "this or nearer" against what the game itself drew there (whatever we
//!   don't draw, the game has drawn, depth and all);
//! * the game's "linear depth" of the same pixel into the target its depth
//!   pre-pass wrote, which its effects and image filters read later;
//! * how much of the sun reaches the pixel into the game's shadow mask
//!   (`t17`), which it made from a depth pre-pass that held none of ours:
//!   the footprints, dust and sparks it draws over our picture read it, and
//!   were sunlit in our shadows (2026-10-26).
//!
//! So from here on the game goes on as if it had drawn our picture itself:
//! what it draws next (effects, whatever is see-through, the interface) is
//! tested against our depth and laid over our colour.
//!
//! The draw is made in the middle of the game's frame, so everything it
//! changes on the game's context is read first and put back after.

use crate::shaders;
use anyhow::Context as _;
use std::ffi::c_void;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11DepthStencilState, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11DomainShader, ID3D11GeometryShader,
    ID3D11HullShader, ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_RENDER_TARGET, D3D11_BLEND_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_ALWAYS, D3D11_COMPARISON_LESS_EQUAL,
    D3D11_CULL_NONE, D3D11_DEPTH_STENCIL_DESC, D3D11_DEPTH_WRITE_MASK_ALL, D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_FILL_SOLID, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_TEXTURE2D_DESC, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;

/// The pixel-shader texture slots our picture and its depth are bound to
/// for the draw. Far above anything the game binds (`t100` and `t101` in
/// `remake_put.hlsl`).
const PICTURE_SLOT: u32 = 100;
/// The pixel-shader texture slot the game's shadow mask is bound to while
/// it draws its scene and its effects: one byte a pixel, 1 for sunlit.
const MASK_SLOT: usize = 17;
/// Every pixel-shader texture slot D3D11 has: binding a texture as a render
/// target unbinds it wherever it is an input, and the game doesn't expect
/// its inputs to go missing.
const TEXTURE_SLOTS: usize = 128;
/// The split line's width, in pixels.
const LINE: u32 = 2;

/// Our shaders and states for the draw, made once on the game's device.
pub struct Takeover {
    quad: ID3D11VertexShader,
    put: ID3D11PixelShader,
    line: ID3D11PixelShader,
    /// Paints one of the game's own draws in a colour that can't be missed
    /// ([`crate::remake::marked`]).
    pub marker: ID3D11PixelShader,
    /// Tested "this or nearer", and written.
    nearer: ID3D11DepthStencilState,
    /// Neither tested nor written: for the line.
    over: ID3D11DepthStencilState,
    /// No culling, clipped to the scissor rectangle.
    clipped: ID3D11RasterizerState,
    opaque: ID3D11BlendState,
    /// The game's shadow mask as a target, by the texture it is.
    mask: std::sync::Mutex<Option<(usize, ID3D11RenderTargetView)>>,
}

impl Takeover {
    pub unsafe fn new(device: &ID3D11Device) -> anyhow::Result<Takeover> {
        let raw = device.as_raw();
        let pixel = |name: &str| shaders::build_ours(raw, name).with_context(|| format!("{name} isn't in the pack's shaders/ours folder, or didn't compile"));
        let depth_state = |test: bool| -> anyhow::Result<ID3D11DepthStencilState> {
            let desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: if test { D3D11_DEPTH_WRITE_MASK_ALL } else { D3D11_DEPTH_WRITE_MASK_ZERO },
                DepthFunc: if test { D3D11_COMPARISON_LESS_EQUAL } else { D3D11_COMPARISON_ALWAYS },
                ..Default::default()
            };
            let mut state = None;
            device.CreateDepthStencilState(&desc, Some(&mut state)).context("a depth state for the picture")?;
            state.context("no depth state")
        };
        let mut clipped = None;
        device
            .CreateRasterizerState(
                &D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: false.into(), ScissorEnable: true.into(), ..Default::default() },
                Some(&mut clipped),
            )
            .context("a rasterizer state for the picture")?;
        let mut blend = D3D11_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC { RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8, ..Default::default() };
        let mut opaque = None;
        device.CreateBlendState(&blend, Some(&mut opaque)).context("a blend state for the picture")?;
        Ok(Takeover {
            quad: shaders::build_ours_vertex(raw, "remake_quad.hlsl").context("remake_quad.hlsl isn't in the pack's shaders/ours folder, or didn't compile")?,
            put: pixel("remake_put.hlsl")?,
            line: pixel("remake_line.hlsl")?,
            marker: pixel("remake_left.hlsl")?,
            nearer: depth_state(true)?,
            over: depth_state(false)?,
            clipped: clipped.context("no rasterizer state")?,
            opaque: opaque.context("no blend state")?,
            mask: Default::default(),
        })
    }

    /// Writes `picture` and its `depths` into the lit scene the game has
    /// bound now, right of `split` (a pixel column; 0 for everywhere), the
    /// game's linear depth into `linear` if there is one, and `sun` into the
    /// game's shadow mask if it is bound. `size` is the size of all of them.
    pub unsafe fn put(
        &self,
        context: &ID3D11DeviceContext,
        picture: &ID3D11ShaderResourceView,
        depths: &ID3D11ShaderResourceView,
        sun: Option<&ID3D11ShaderResourceView>,
        linear: Option<&ID3D11RenderTargetView>,
        size: (u32, u32),
        split: u32,
    ) {
        // What the game has set, of what the draw changes.
        let mut targets: [Option<ID3D11RenderTargetView>; 8] = Default::default();
        let mut depth: Option<ID3D11DepthStencilView> = None;
        context.OMGetRenderTargets(Some(&mut targets), Some(&mut depth));
        let Some(scene) = targets[0].clone() else { return };
        let (mut blend, mut blend_factor, mut sample_mask): (Option<ID3D11BlendState>, _, _) = (None, [0f32; 4], 0u32);
        context.OMGetBlendState(Some(&mut blend), Some(&mut blend_factor), Some(&mut sample_mask));
        let (mut depth_state, mut stencil_ref): (Option<ID3D11DepthStencilState>, _) = (None, 0u32);
        context.OMGetDepthStencilState(Some(&mut depth_state), Some(&mut stencil_ref));
        let rasterizer: Option<ID3D11RasterizerState> = context.RSGetState().ok();
        let mut viewports = [D3D11_VIEWPORT::default(); 16];
        let mut viewport_count = viewports.len() as u32;
        context.RSGetViewports(&mut viewport_count, Some(viewports.as_mut_ptr()));
        let mut rects = [RECT::default(); 16];
        let mut rect_count = rects.len() as u32;
        context.RSGetScissorRects(&mut rect_count, Some(rects.as_mut_ptr()));
        let layout: Option<ID3D11InputLayout> = context.IAGetInputLayout().ok();
        let topology: D3D_PRIMITIVE_TOPOLOGY = context.IAGetPrimitiveTopology();
        let (mut vertex, mut hull, mut domain, mut geometry, mut pixel): (
            Option<ID3D11VertexShader>,
            Option<ID3D11HullShader>,
            Option<ID3D11DomainShader>,
            Option<ID3D11GeometryShader>,
            Option<ID3D11PixelShader>,
        ) = Default::default();
        context.VSGetShader(&mut vertex, None, None);
        context.HSGetShader(&mut hull, None, None);
        context.DSGetShader(&mut domain, None, None);
        context.GSGetShader(&mut geometry, None, None);
        context.PSGetShader(&mut pixel, None, None);
        let mut textures: [Option<ID3D11ShaderResourceView>; TEXTURE_SLOTS] = std::array::from_fn(|_| None);
        context.PSGetShaderResources(0, Some(&mut textures));

        // Ours.
        context.IASetInputLayout(None);
        context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.VSSetShader(&self.quad, None);
        context.HSSetShader(None, None);
        context.DSSetShader(None, None);
        context.GSSetShader(None, None);
        context.RSSetState(&self.clipped);
        context.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() }]));
        context.OMSetBlendState(&self.opaque, None, u32::MAX);
        let (width, height) = (size.0 as i32, size.1 as i32);
        let split = (split as i32).min(width);

        // The picture: colour, linear depth, the sun and depth at once.
        let mask = sun.and(self.mask_target(context, textures[MASK_SLOT].as_ref(), size));
        context.OMSetRenderTargets(Some(&[Some(scene.clone()), linear.cloned(), mask]), depth.as_ref());
        context.PSSetShaderResources(PICTURE_SLOT, Some(&[Some(picture.clone()), Some(depths.clone()), sun.cloned()]));
        shaders::bind_unnoticed(context.as_raw(), self.put.as_raw());
        context.OMSetDepthStencilState(&self.nearer, 0);
        context.RSSetScissorRects(Some(&[RECT { left: split, top: 0, right: width, bottom: height }]));
        context.Draw(3, 0);

        // The line that marks the split.
        if split > 0 {
            context.OMSetRenderTargets(Some(&[Some(scene.clone())]), depth.as_ref());
            shaders::bind_unnoticed(context.as_raw(), self.line.as_raw());
            context.OMSetDepthStencilState(&self.over, 0);
            context.RSSetScissorRects(Some(&[RECT { left: split, top: 0, right: (split + LINE as i32).min(width), bottom: height }]));
            context.Draw(3, 0);
        }

        // The game's again.
        context.PSSetShaderResources(PICTURE_SLOT, Some(&[None, None, None]));
        context.OMSetRenderTargets(Some(&targets), depth.as_ref());
        context.PSSetShaderResources(0, Some(&textures));
        context.OMSetBlendState(blend.as_ref(), Some(&blend_factor), sample_mask);
        context.OMSetDepthStencilState(depth_state.as_ref(), stencil_ref);
        context.RSSetState(rasterizer.as_ref());
        context.RSSetViewports(Some(&viewports[..(viewport_count as usize).min(viewports.len())]));
        context.RSSetScissorRects(Some(&rects[..(rect_count as usize).min(rects.len())]));
        context.IASetInputLayout(layout.as_ref());
        context.IASetPrimitiveTopology(topology);
        context.VSSetShader(vertex.as_ref(), None);
        context.HSSetShader(hull.as_ref(), None);
        context.DSSetShader(domain.as_ref(), None);
        context.GSSetShader(geometry.as_ref(), None);
        shaders::bind_unnoticed(context.as_raw(), pixel.as_ref().map_or(std::ptr::null_mut(), |shader| shader.as_raw()));
    }
}

impl Takeover {
    /// The game's shadow mask, bound at `t17`, as a target: if it is one
    /// byte a pixel and `size`, as it is in every frame traced.
    unsafe fn mask_target(&self, context: &ID3D11DeviceContext, bound: Option<&ID3D11ShaderResourceView>, size: (u32, u32)) -> Option<ID3D11RenderTargetView> {
        let texture: ID3D11Texture2D = bound?.GetResource().ok()?.cast().ok()?;
        let key = texture.as_raw() as usize;
        let mut kept = self.mask.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, target)) = kept.as_ref().filter(|(of, _)| *of == key) {
            return Some(target.clone());
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_R8_UNORM || (desc.Width, desc.Height) != size || desc.BindFlags & D3D11_BIND_RENDER_TARGET.0 as u32 == 0 {
            return None;
        }
        let mut target = None;
        context.GetDevice().ok()?.CreateRenderTargetView(&texture, None, Some(&mut target)).ok()?;
        let target = target?;
        *kept = Some((key, target.clone()));
        Some(target)
    }
}

/// The marker shader as the draw hooks take it: a raw pointer the bridge
/// keeps alive.
pub fn marker_pointer(takeover: &Takeover) -> *mut c_void {
    takeover.marker.as_raw()
}
