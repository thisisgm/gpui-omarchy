use crate::tokens::{
    Ink, Rgb8, SemanticPalette, Surface, contrast_ratio, meets_aa_large_or_ui, meets_aa_text,
};

const BLACK: Rgb8 = Rgb8::from_hex(0);
const WHITE: Rgb8 = Rgb8::from_hex(0xffffff);

#[test]
fn srgb_hex_and_luminance_known_vectors() {
    let color = Rgb8::from_hex(0xff123456);
    assert_eq!(
        color,
        Rgb8 {
            r: 0x12,
            g: 0x34,
            b: 0x56
        }
    );
    assert_eq!(color.to_hex(), 0x123456);

    for (color, luminance) in [
        (BLACK, 0.0),
        (WHITE, 1.0),
        (Rgb8::from_hex(0xff0000), 0.2126),
        (Rgb8::from_hex(0x00ff00), 0.7152),
        (Rgb8::from_hex(0x0000ff), 0.0722),
        (Rgb8::from_hex(0x0a0a0a), 0.003035269835488375),
        (Rgb8::from_hex(0x0b0b0b), 0.003346535763899161),
    ] {
        assert!((color.relative_luminance() - luminance).abs() < 1e-12);
    }

    assert!((contrast_ratio(BLACK, WHITE) - 21.0).abs() < 1e-12);
    assert_eq!(contrast_ratio(BLACK, WHITE), contrast_ratio(WHITE, BLACK));
    assert_eq!(contrast_ratio(color, color), 1.0);
}

#[test]
fn aa_thresholds_use_unrounded_ratios() {
    assert!(meets_aa_text(Rgb8::from_hex(0x767676), WHITE));
    assert!(!meets_aa_text(Rgb8::from_hex(0x777777), WHITE));
    assert!(meets_aa_large_or_ui(Rgb8::from_hex(0x949494), WHITE));
    assert!(!meets_aa_large_or_ui(Rgb8::from_hex(0x959595), WHITE));
}

#[test]
fn palette_resolves_roles_and_audits_text_and_ui_pairs() {
    let distinct = SemanticPalette::new(
        |role| Rgb8::from_hex(0x110000 + role as u32),
        |role| Rgb8::from_hex(0x220000 + role as u32),
    );
    for result in distinct.audit_pairs() {
        assert_eq!(
            distinct.surface(result.surface).to_hex(),
            0x110000 + result.surface as u32
        );
        assert_eq!(
            distinct.ink(result.ink).to_hex(),
            0x220000 + result.ink as u32
        );
    }
    assert_eq!(
        distinct.ink(Ink::Disabled).to_hex(),
        0x220000 + Ink::Disabled as u32
    );

    let palette = SemanticPalette::new(
        |surface| {
            if surface == Surface::Accent {
                BLACK
            } else {
                WHITE
            }
        },
        |ink| match ink {
            Ink::OnAccent | Ink::Disabled => WHITE,
            Ink::Accent => Rgb8::from_hex(0x949494),
            _ => BLACK,
        },
    );
    let checks = palette.audit_pairs().collect::<Vec<_>>();
    assert_eq!(
        checks.iter().filter(|check| check.minimum == 3.0).count(),
        2
    );
    assert!(checks.iter().all(|check| check.ink != Ink::Disabled));
    let failed = checks
        .iter()
        .filter(|check| !check.passes())
        .collect::<Vec<_>>();
    assert_eq!(failed.len(), 1);
    assert_eq!(
        (failed[0].surface, failed[0].ink, failed[0].minimum),
        (Surface::Canvas, Ink::Accent, 4.5)
    );
}
