use gpui::{Hsla, Instant, Rgba, point, px, rgb};
use gpui_motion::{Oklab, OklabSpring, Spring, SpringConfig, Stagger, VelocityTracker, lerp_oklab};
use std::time::Duration;

#[test]
fn spring_matches_constant_target_across_time_steps() {
    for damping in [0., 8., 20., 45., 1000.] {
        let mut spring = Spring::new(
            -3.,
            SpringConfig {
                damping,
                stiffness: 100.,
                ..SpringConfig::default()
            },
        );
        spring.set_target(20.);
        spring.set_velocity(-15.);
        let mut split = spring.clone();
        let whole = spring.step(0.25);
        for _ in 0..25 {
            split.step(0.01);
        }
        let split = split.state();
        assert!((whole.position - split.position).abs() < 0.0001);
        assert!((whole.velocity - split.velocity).abs() < 0.0001);
    }
}

#[test]
fn spring_settles_and_handles_bad_deltas() {
    let mut spring = Spring::new(0., SpringConfig::default());
    spring.set_target(100.);
    for dt in [0., -1., f32::NAN, f32::INFINITY] {
        assert_eq!(spring.step(dt).position, 0.);
    }
    let early = spring.step(0.01);
    assert!(early.position > 0. && early.position < 100.);
    assert!(early.velocity > 0.);
    for _ in 0..240 {
        spring.step(1. / 120.);
    }
    assert!(spring.is_settled());
    assert_eq!(spring.state().position, 100.);
    spring.set_target(10.);
    assert_eq!(spring.step(2.).position, 10.);
    spring.set_target(-4.);
    let state = spring.step_with_reduce_motion(0., true);
    assert_eq!(state.position, -4.);
    assert_eq!(state.velocity, 0.);
}

#[test]
fn spring_settles_at_screen_coordinates() {
    let mut stalled = Vec::new();
    for (target, hz) in [
        (800., 120.),
        (1000., 120.),
        (1920., 60.),
        (20_000., 240.),
        (1e20, 120.),
    ] {
        let mut spring = Spring::new(0., SpringConfig::default());
        spring.set_target(target);
        for _ in 0..1200 {
            spring.step(1. / hz);
        }
        println!("Spring: {target} at {hz} Hz, {:?}", spring.state());
        if spring.is_settled() {
            assert_eq!(spring.state().position, target);
            assert_eq!(spring.state().velocity, 0.);
        } else {
            stalled.push((target, hz));
        }
    }
    assert!(stalled.is_empty(), "spring stalled for {stalled:?}");
}

#[test]
fn oklab_round_trips_srgb_and_alpha() {
    for r in 0..=12 {
        for g in 0..=12 {
            for b in 0..=12 {
                let original = Rgba {
                    r: r as f32 / 12.,
                    g: g as f32 / 12.,
                    b: b as f32 / 12.,
                    a: 0.42,
                };
                let result = Rgba::from(Oklab::from(original));
                assert!((original.r - result.r).abs() < 0.00001);
                assert!((original.g - result.g).abs() < 0.00001);
                assert!((original.b - result.b).abs() < 0.00001);
                assert_eq!(original.a, result.a);
            }
        }
    }
    let red = Oklab::from(rgb(0xff0000));
    assert!((red.l - 0.627955).abs() < 0.000001);
    assert!((red.a - 0.224863).abs() < 0.000001);
    assert!((red.b - 0.125846).abs() < 0.000001);
    let hsla = Hsla::from(rgb(0xff44aa)).alpha(0.3);
    let result = Hsla::from(Oklab::from(hsla));
    assert!((hsla.h - result.h).abs() < 0.00001);
    assert_eq!(hsla.a, result.a);
}

#[test]
fn oklab_blends_lightness_and_springs_to_target() {
    let black = Oklab::from(rgb(0x000000));
    let white = Oklab::from(rgb(0xffffff));
    assert_eq!(lerp_oklab(black, white, f32::NAN), black);
    assert_eq!(lerp_oklab(black, white, -1.), black);
    assert_eq!(lerp_oklab(black, white, 2.), white);
    let midpoint = Rgba::from(lerp_oklab(black, white, 0.5));
    assert!((midpoint.r - 0.388573).abs() < 0.00001);
    assert!((midpoint.g - midpoint.r).abs() < 0.00001);

    let mut spring = OklabSpring::new(black, SpringConfig::default());
    let target = Oklab {
        alpha: 0.3,
        ..white
    };
    spring.set_target(target);
    let early = spring.step(0.1, false);
    assert!(early.l > black.l && early.l < white.l);
    assert!(early.alpha > target.alpha && early.alpha < black.alpha);
    assert_eq!(spring.step(0., true), target);
    assert!(spring.is_settled());
}

#[test]
fn oklab_sanitizes_nonfinite_colors() {
    let bad = Oklab {
        l: f32::NAN,
        a: f32::INFINITY,
        b: f32::NEG_INFINITY,
        alpha: f32::NAN,
    };
    let transparent = Oklab::default();
    assert_eq!(Rgba::from(bad), Rgba::from(transparent));
    assert_eq!(lerp_oklab(bad, transparent, 0.5), transparent);
    let mut spring = OklabSpring::new(bad, SpringConfig::default());
    assert_eq!(spring.color(), transparent);
    spring.set_target(rgb(0xffffff));
    spring.step(0.1, false);
    spring.set_target(bad);
    assert_eq!(spring.step(0., true), transparent);

    let rgba = Rgba {
        r: f32::NAN,
        g: f32::INFINITY,
        b: f32::NEG_INFINITY,
        a: 2.,
    };
    assert_eq!(Oklab::from(rgba), Oklab::from(rgb(0x00ff00)));
    let hsla = Hsla {
        h: f32::INFINITY,
        s: f32::NAN,
        l: f32::INFINITY,
        a: f32::NEG_INFINITY,
    };
    let white = Oklab {
        alpha: 0.,
        ..Oklab::from(rgb(0xffffff))
    };
    assert_eq!(Oklab::from(hsla), white);
}

#[test]
fn velocity_prunes_and_handles_duplicate_or_reordered_input() {
    let origin = Instant::now();
    let ms = |n| origin + Duration::from_millis(n);
    let mut tracker = VelocityTracker::default();
    assert_eq!(tracker.velocity(), point(px(0.), px(0.)));
    tracker.record(point(px(10.), px(0.)), ms(0));
    tracker.record(point(px(0.), px(0.)), ms(0));
    assert_eq!(tracker.velocity(), point(px(0.), px(0.)));
    tracker.record(point(px(5.), px(-10.)), ms(50));
    tracker.record(point(px(900.), px(900.)), ms(40));
    tracker.record(point(px(f32::NAN), px(0.)), ms(75));
    assert_eq!(tracker.velocity(), point(px(100.), px(-200.)));
    tracker.record(point(px(20.), px(-25.)), ms(125));
    assert_eq!(tracker.velocity(), point(px(200.), px(-200.)));
    assert_eq!(tracker.velocity_at(ms(230)), point(px(0.), px(0.)));
    tracker.clear();
    assert_eq!(tracker.velocity(), point(px(0.), px(0.)));
}

#[test]
fn velocity_ring_overwrites_oldest_at_capacity() {
    let origin = Instant::now();
    let mut tracker = VelocityTracker::new(Duration::from_secs(1));
    for index in 0..32 {
        let position = if index < 16 { 0. } else { index as f32 };
        tracker.record(
            point(px(position), px(0.)),
            origin + Duration::from_millis(index),
        );
    }
    assert_eq!(tracker.velocity(), point(px(1000.), px(0.)));
}

#[test]
fn stagger_compresses_large_lists_without_overflow() {
    let ms = Duration::from_millis;
    let uncapped = Stagger {
        interval: ms(20),
        max_total_delay: None,
    };
    let capped = Stagger {
        max_total_delay: Some(ms(100)),
        ..uncapped
    };
    assert_eq!(capped.delay_for(1, 0), Duration::ZERO);
    assert_eq!(capped.delay_for(99, 1), Duration::ZERO);
    assert_eq!(capped.delay_for(2, 5), ms(40));
    assert_eq!(capped.delay_for(5, 11), ms(50));
    assert_eq!(capped.delay_for(usize::MAX, usize::MAX), ms(100));
    assert_eq!(capped.progress_for(5, 11, ms(49), ms(0)), 0.);
    assert_eq!(capped.progress_for(5, 11, ms(50), ms(0)), 1.);
    assert_eq!(capped.progress_for(5, 11, ms(60), ms(20)), 0.5);
    let reduced = capped.progress_for_with_reduce_motion(9, 11, ms(0), ms(20), true);
    assert_eq!(reduced, 1.);
    let huge = Stagger {
        interval: Duration::MAX,
        max_total_delay: None,
    };
    assert_eq!(huge.delay_for(usize::MAX, usize::MAX), Duration::MAX);
}
