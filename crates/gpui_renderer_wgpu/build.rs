fn main() {
    println!("cargo:rerun-if-changed=src/shaders.wgsl");
    println!("cargo:rerun-if-changed=src/shaders_storage.wgsl");
    println!("cargo:rerun-if-changed=src/shaders_backdrop_blur.wgsl");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "linux" && target_os != "freebsd" {
        return;
    }

    compile(
        &format!(
            "{}{}",
            include_str!("src/shaders.wgsl"),
            include_str!("src/shaders_storage.wgsl")
        ),
        "storage_shaders.spv",
    );
    compile(
        include_str!("src/shaders_backdrop_blur.wgsl"),
        "backdrop_blur_shaders.spv",
    );
}

fn compile(source: &str, output: &str) {
    let module = naga::front::wgsl::parse_str(source).expect("gpui shader WGSL should parse");
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .expect("gpui shader WGSL should validate");

    let mut capabilities = naga::FastHashSet::default();
    capabilities.extend([
        naga::back::spv::Capability::Shader,
        naga::back::spv::Capability::Matrix,
        naga::back::spv::Capability::Sampled1D,
        naga::back::spv::Capability::Image1D,
        naga::back::spv::Capability::ImageQuery,
        naga::back::spv::Capability::StorageImageExtendedFormats,
        naga::back::spv::Capability::DerivativeControl,
    ]);
    let options = naga::back::spv::Options {
        lang_version: (1, 0),
        flags: naga::back::spv::WriterFlags::FORCE_POINT_SIZE,
        capabilities: Some(capabilities),
        bounds_check_policies: naga::proc::BoundsCheckPolicies {
            index: naga::proc::BoundsCheckPolicy::Restrict,
            buffer: naga::proc::BoundsCheckPolicy::Restrict,
            image_load: naga::proc::BoundsCheckPolicy::Restrict,
            binding_array: naga::proc::BoundsCheckPolicy::Unchecked,
        },
        zero_initialize_workgroup_memory:
            naga::back::spv::ZeroInitializeWorkgroupMemoryMode::Polyfill,
        force_loop_bounding: true,
        ray_query_initialization_tracking: true,
        use_storage_input_output_16: false,
        // Relies on every GPUI bind group layout declaring contiguous bindings starting at 0
        // (globals 0..=1, instances 0, path tiles 0..=2, texture 0..=1, blur parameters 0) so wgpu-hal's renumbering
        // matches these identity bindings. Any sparse binding gap would break passthrough silently.
        fake_missing_bindings: true,
        binding_map: Default::default(),
        debug_info: None,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        trace_ray_argument_validation: true,
        emit_int_div_checks: true,
    };

    let words = naga::back::spv::write_vec(&module, &info, &options, None)
        .expect("gpui shader SPIR-V emission should succeed");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    std::fs::write(out_dir.join(output), &bytes).expect("write precompiled shader");
}
