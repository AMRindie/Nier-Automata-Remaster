//! # na_render — wgpu renderer for NieR:Automata assets
//!
//! * [`gpu`] — instance/adapter/device creation (needs BC texture support)
//! * [`texture`] — DDS ([`na_formats::dds::Texture`]) upload
//! * [`model`] — a WMB model's buffers, draws and materials on the GPU
//! * [`lod`] — which of a model's batches stand for which, by level of detail
//! * [`grass`] — grass grown on the GPU where the game has patches of it
//! * [`skin`] — the table skin's scattered light is read from
//! * [`fog`] — fog with the sun in it: distance haze and shafts of light
//! * [`renderer`] — the frame: shadows, the jittered HDR scene pass with the
//!   sky, auto-exposure, then the TAA resolve that presents it
//! * [`camera`] — an orbit camera with reversed-Z infinite projection
//! * [`shadow`] — sun shadows: a ladder of cascades with PCSS
//! * [`sky`], [`photometry`] — the sun and sky in real photometric units
//! * [`exposure`] — GPU histogram auto-exposure
//! * [`taa`] — temporal anti-aliasing, which also presents the frame
//! * [`upscale`] — DLSS and FSR 3.1: anti-aliasing and upscaling by the
//!   vendors' own libraries, on wgpu's D3D12 device
//!
//! Windowing lives in the app (`na_viewer`). This crate only needs a device
//! and a target view, so it renders offscreen just as well.

pub mod bounce;
pub mod camera;
pub mod culling;
pub mod ddgi;
pub mod exposure;
pub mod fog;
pub mod gpu;
pub mod grass;
pub mod lamp_shadow;
pub mod lod;
pub mod model;
pub mod photometry;
pub mod skin;
pub mod renderer;
pub mod ripples;
pub mod rt;
pub mod shadow;
pub mod sky;
pub mod stream;
pub mod taa;
pub mod texture;
pub mod upscale;

pub use camera::OrbitCamera;
pub use fog::{FogSettings, Shafts};
pub use gpu::Gpu;
pub use grass::{GrassKit, GrassSettings, GrassStamp, Lawn, Turf, TurfSource};
pub use model::{GpuModel, Instances, PosedDraw, Poses};
pub use ripples::{WaterSettings, WaterStir, WetPrint};
pub use renderer::{DebugView, Depths, FrameParams, FrameStats, Materials, Present, Renderer, Scene, CUBE_BYTES, CUBE_LEVELS, CUBE_SIDE, DEPTH_OUTPUT_FORMAT, MAX_CUBES, MAX_LAMPS, MAX_SPOTS, SUN_OUTPUT_FORMAT};
pub use exposure::ExposureLimits;
pub use shadow::{Occlusion, ShadowSettings};
pub use sky::SkyState;
pub use upscale::{Scale, Smoothing};
