use super::*;

#[test]
fn shared_compile_cache_reuses_exact_graph_and_preserves_owned_api() {
    let (scene, registry) = synthesized_builtin_blur_scene(2);
    let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
    let damage = full_test_damage(bounds);
    let options = FrameExecutionCompileOptions {
        precomputed_window_blur: true,
        ..Default::default()
    };
    let compile = || {
        compile_shared_frame_execution_variants_with_options(
            &scene, &damage, bounds, &registry, options,
        )
        .unwrap()
    };
    let first = compile();
    let second = compile();
    assert!(Arc::ptr_eq(&first.exact, &second.exact));
    if let (Some(a), Some(b)) = (&first.precomputed, &second.precomputed) {
        assert!(Arc::ptr_eq(a, b));
    }
    let owned =
        compile_frame_execution_variants_with_options(&scene, &damage, bounds, &registry, options)
            .unwrap();
    assert_eq!(owned, first.to_owned_variants());
    let changed = compile_shared_frame_execution_variants_with_options(
        &scene,
        &EffectRegion::from_rect(EffectRect::new(30, 40, 3, 4).unwrap()),
        bounds,
        &registry,
        options,
    )
    .unwrap();
    assert!(!Arc::ptr_eq(&first.exact, &changed.exact));
}
