use super::*;

fn register(registry: &mut ExternalCompositorRegistry) -> ExternalSlotHandle {
    registry
        .register(
            ExternalSlotDescriptor {
                format: ExternalSlotFormat::Rgba8Unorm,
                alpha_mode: AlphaMode::PreMultiplied,
                width: 64,
                height: 64,
                sample_count: 1,
                context_generation: registry.current_context_generation(),
            },
            Box::new(()),
        )
        .expect("register compositor")
}

#[test]
fn superseded_scene_releases_unregistered_slots_and_keeps_replayed_slots_in_flight() {
    let mut registry = ExternalCompositorRegistry::new();
    let discarded = register(&mut registry);
    let replayed = register(&mut registry);
    registry.replace_scene([], [discarded, replayed], 1);
    assert!(matches!(
        registry.unregister(discarded),
        Ok(UnregisterOutcome::Deferred { .. })
    ));
    assert!(registry.needs_processing(discarded));

    registry.replace_scene([discarded, replayed], [replayed], 2);
    assert!(registry.descriptor(discarded).is_none());
    assert!(!registry.needs_processing(discarded));
    assert!(matches!(
        registry.unregister(replayed),
        Ok(UnregisterOutcome::Deferred {
            until_after_frame: 2
        })
    ));
    assert!(registry.needs_processing(replayed));
    registry.mark_processed(replayed);
    assert!(!registry.needs_processing(replayed));
    registry.drain_pending_removals();
    assert!(registry.descriptor(replayed).is_none());
}

#[test]
fn drawable_deferral_and_layout_replacement_do_not_report_processing() {
    let mut registry = ExternalCompositorRegistry::new();
    let handle = register(&mut registry);
    let mut processed = registry.notify_when_processed(handle).expect("watch slot");
    registry.replace_scene([], [handle], 1);
    assert!(registry.needs_processing(handle));
    assert_eq!(processed.try_recv(), Ok(None));

    registry.replace_scene([handle], [], 2);
    assert!(!registry.needs_processing(handle));
    assert_eq!(processed.try_recv(), Ok(None));

    registry.replace_scene([], [handle], 3);
    assert!(registry.needs_processing(handle));
    registry.mark_processed(handle);
    assert!(!registry.needs_processing(handle));
    assert_eq!(processed.try_recv(), Ok(Some(())));
}
