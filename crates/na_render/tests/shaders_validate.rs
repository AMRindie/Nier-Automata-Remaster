// The lit shaders parse and validate (naga), without a device.
fn check(name: &str, src: &str) {
    use wgpu::naga;
    let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
}
#[test]
fn lit_shaders_validate() {
    check("model", concat!(include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/atmosphere.wgsl"), include_str!("../src/shaders/shadow_common.wgsl"), include_str!("../src/shaders/ddgi_common.wgsl"), include_str!("../src/shaders/ddgi_lit.wgsl"), include_str!("../src/shaders/rt_reflect_none.wgsl"), include_str!("../src/shaders/guides.wgsl"), include_str!("../src/shaders/model.wgsl")));
    check("grass", concat!(include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/atmosphere.wgsl"), include_str!("../src/shaders/shadow_common.wgsl"), include_str!("../src/shaders/ddgi_common.wgsl"), include_str!("../src/shaders/ddgi_lit.wgsl"), include_str!("../src/shaders/grass_blades.wgsl"), include_str!("../src/shaders/guides.wgsl"), include_str!("../src/shaders/grass.wgsl")));
    check("cube_grid", include_str!("../src/shaders/cube_grid.wgsl"));
    check("ddgi_update", concat!("enable wgpu_ray_query;
", include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/atmosphere.wgsl"), include_str!("../src/shaders/ddgi_update.wgsl"), include_str!("../src/shaders/screen_gi.wgsl"), include_str!("../src/shaders/ray_cut.wgsl"), include_str!("../src/shaders/ddgi_common.wgsl")));
    check("path", concat!(include_str!("../src/shaders/rt_reflect.wgsl"), include_str!("../src/shaders/ray_cut.wgsl"), include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/atmosphere.wgsl"), include_str!("../src/shaders/ddgi_common.wgsl"), include_str!("../src/shaders/ddgi_lit.wgsl"), include_str!("../src/shaders/guides.wgsl"), include_str!("../src/shaders/screen_gi.wgsl"), include_str!("../src/shaders/path.wgsl")));
    check("model_rays", concat!(include_str!("../src/shaders/rt_reflect.wgsl"), include_str!("../src/shaders/ray_cut.wgsl"), include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/atmosphere.wgsl"), include_str!("../src/shaders/shadow_common.wgsl"), include_str!("../src/shaders/ddgi_common.wgsl"), include_str!("../src/shaders/ddgi_lit.wgsl"), include_str!("../src/shaders/guides.wgsl"), include_str!("../src/shaders/model.wgsl")));
    check("model_ssr", concat!(include_str!("../src/shaders/ssr_reflect.wgsl"), include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/atmosphere.wgsl"), include_str!("../src/shaders/shadow_common.wgsl"), include_str!("../src/shaders/ddgi_common.wgsl"), include_str!("../src/shaders/ddgi_lit.wgsl"), include_str!("../src/shaders/guides.wgsl"), include_str!("../src/shaders/model.wgsl")));
    check("grass_rays", concat!(include_str!("../src/shaders/grass_blades.wgsl"), include_str!("../src/shaders/grass_rays.wgsl")));
    check("sun_mask_rays", concat!(include_str!("../src/shaders/rt_rays.wgsl"), include_str!("../src/shaders/ray_cut.wgsl"), include_str!("../src/shaders/frame.wgsl"), include_str!("../src/shaders/shadow_common.wgsl"), include_str!("../src/shaders/sun_mask.wgsl"), include_str!("../src/shaders/sun_rays_temporal.wgsl")));
}
