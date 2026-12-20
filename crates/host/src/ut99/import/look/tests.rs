//! The look on its own: reading each renderer, the tone matrix, the other
//! units, the build table and the never-written keys. The import as a
//! whole (list, Import, Undo) is tested in `import/tests.rs`.

use std::fs;
use std::path::Path;

use super::builds::{Build, BUILDS};
use super::model::{
    Aa, Arch, Bloom, Curve, Filter, Light, Platform, Profile, Renderer, Unit, World,
};
#[cfg(unix)]
use super::prepare;
use super::tone::{self, diff, D3d9Gamma, Written};
use super::write::{self, never, Out};
use super::{units, Skip};
use crate::ut99::import::read::{read_folder, OldFile};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;

fn old_file(text: &str) -> OldFile {
    OldFile {
        file: SettingsFile::UnrealTournament,
        doc: IniDoc::parse(text.as_bytes()),
        single_byte: false,
    }
}

/// An old `UnrealTournament.ini` using `renderer` at client brightness
/// `b`, its section holding `lines`.
fn ini(renderer: Renderer, b: f64, lines: &str) -> String {
    format!(
        "[Engine.Engine]\r\nGameRenderDevice={s}\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n\
         [WinDrv.WindowsClient]\r\nBrightness={b}\r\nStartupFullscreen=True\r\n\r\n[{s}]\r\n{lines}",
        s = renderer.section(),
    )
}

fn look(renderer: Renderer, b: f64, lines: &str) -> super::model::Look {
    super::source::read(
        &old_file(&ini(renderer, b, lines)),
        renderer,
        Profile::Rc7,
        Platform::Windows,
    )
}

fn tone_of(renderer: Renderer, b: f64, lines: &str) -> super::model::Tone {
    match look(renderer, b, lines).tone {
        Unit::Read(t) => t,
        other => panic!("tone not read: {other:?}"),
    }
}

fn value<'a>(out: &'a Out, r: Renderer, key: &str) -> Option<&'a str> {
    out.sets
        .iter()
        .find(|s| s.section == r.section() && s.key == key)
        .map(|s| s.value.as_str())
}

fn key<'a>(w: &'a Written, name: &str) -> Option<&'a str> {
    w.keys
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.as_str())
}

const D3D11: Renderer = Renderer::D3d11;
const VULKAN: Renderer = Renderer::Vulkan;
const ICBIND: Renderer = Renderer::Icbind;
const OPENGL: Renderer = Renderer::OpenGl;
const XOPENGL: Renderer = Renderer::XOpenGl;
const D3D9: Renderer = Renderer::D3d9;

// ---- independent decoders --------------------------------------------------

/// The written keys of `r` drawn through that renderer's formula, written
/// out again here from the source (not from the module's encoders).
fn decode(r: Renderer, w: &Written, b: f64) -> [tone::Ramp; 3] {
    let f = |name: &str| -> f64 { key(w, name).map_or(0.0, |v| v.parse().unwrap()) };
    let chan = [
        f("GammaOffsetRed"),
        f("GammaOffsetGreen"),
        f("GammaOffsetBlue"),
    ];
    let grey = |g: &dyn Fn(f64) -> f64| -> tone::Ramp {
        std::array::from_fn(|i| g(i as f64 / 255.0).clamp(0.0, 1.0))
    };
    let wb = (2.0 * b).clamp(0.05, 2.99);
    match r {
        Renderer::D3d11 | Renderer::Vulkan => {
            let lb: f64 = f("LinearBrightness");
            let ct: f64 = f("Contrast");
            let c = if ct >= 128.0 {
                1.0 + (ct - 128.0) / 127.0 * 3.0
            } else {
                (ct / 128.0).max(0.1)
            };
            let a = if lb >= 128.0 {
                (lb - 128.0) / 127.0 * 1.8
            } else {
                (128.0 - lb) / 128.0 * -1.8
            } / 2.0;
            let xo = key(w, "GammaMode") == Some("XOpenGL");
            std::array::from_fn(|i| {
                let s = f("GammaOffset") + chan[i];
                grey(&|x| {
                    let p = (c * x - (c - 1.0) / 2.0 + a).max(0.0);
                    if xo {
                        let k = if s + 2.0 > 0.0 { s + 1.0 } else { 1.0 };
                        tone::lift(wb, p.min(1.0)).powf(1.0 / k)
                    } else {
                        p.powf(1.0 / (wb + s).max(0.001))
                    }
                })
            })
        }
        Renderer::Icbind => std::array::from_fn(|i| {
            let k = if key(w, "GammaMode") == Some("XOpenGL") {
                2.0 * b + f("GammaOffset")
            } else {
                1.25 * (2.0 * b + f("GammaOffset") + chan[i])
            };
            grey(&|x| x.powf(1.0 / k))
        }),
        Renderer::OpenGl => {
            // OpenGL.cpp: SetColorCorrection(B, O+Red, O+Green, O+Blue) into
            // parameters (Red, Blue, Green).
            let s = [
                f("GammaOffset") + chan[0],
                f("GammaOffset") + chan[2],
                f("GammaOffset") + chan[1],
            ];
            std::array::from_fn(|i| {
                let k = if s[i] + 2.0 > 0.0 { s[i] + 1.0 } else { 1.0 };
                grey(&|x| tone::lift(wb, x).powf(1.0 / k))
            })
        }
        Renderer::XOpenGl => {
            let k = (b + 0.1) * f("GammaMultiplier");
            let one = grey(&|x| x.powf(1.0 / k));
            [one, one, one]
        }
        Renderer::D3d9 => {
            let a = f("Brightness").clamp(-50.0, 50.0) / 255.0;
            std::array::from_fn(|i| {
                let k = (2.5 * (b + f("GammaOffset") + chan[i])).max(0.0001);
                grey(&|x| (x + a).clamp(0.0, 1.0).powf(1.0 / k))
            })
        }
    }
}

// ---- the tone matrix -------------------------------------------------------

/// One cell: the keys that must be written (channel offsets not named must
/// be zero), the largest and mean difference in grey levels, and the
/// largest difference of the previous per-renderer design, which the one
/// fit rule never exceeds.
struct Cell {
    target: Renderer,
    keys: &'static [(&'static str, &'static str)],
    max: f64,
    mean: f64,
    design_max: f64,
}

const fn exact(target: Renderer, keys: &'static [(&'static str, &'static str)]) -> Cell {
    Cell {
        target,
        keys,
        max: 0.0,
        mean: 0.0,
        design_max: 0.0,
    }
}

const fn near(
    target: Renderer,
    keys: &'static [(&'static str, &'static str)],
    max: f64,
    mean: f64,
    design_max: f64,
) -> Cell {
    Cell {
        target,
        keys,
        max,
        mean,
        design_max,
    }
}

fn matrix() -> Vec<(&'static str, Renderer, &'static str, Vec<Cell>)> {
    vec![
        (
            "D3D11 D3D9 mode, blue offset",
            D3D11,
            "GammaMode=D3D9\r\nGammaOffset=0.1\r\nGammaOffsetBlue=0.05\r\n",
            vec![
                exact(
                    D3D11,
                    &[
                        ("GammaMode", "D3D9"),
                        ("GammaOffset", "0.100000"),
                        ("GammaOffsetBlue", "0.050000"),
                    ],
                ),
                exact(
                    ICBIND,
                    &[
                        ("GammaMode", "DX9"),
                        ("GammaOffset", "-0.200000"),
                        ("GammaOffsetBlue", "0.040000"),
                    ],
                ),
                near(
                    OPENGL,
                    &[
                        ("UseShaderGamma", "True"),
                        ("GammaOffset", "0.199000"),
                        ("GammaOffsetGreen", "0.044000"),
                    ],
                    7.25047,
                    4.68722,
                    7.73623,
                ),
                near(
                    XOPENGL,
                    &[("GammaMultiplier", "1.906250")],
                    1.55058,
                    0.99905,
                    2.01876,
                ),
                exact(
                    D3D9,
                    &[
                        ("GammaOffset", "-0.100000"),
                        ("GammaOffsetBlue", "0.020000"),
                        ("Brightness", "0"),
                    ],
                ),
            ],
        ),
        (
            "D3D11 XOpenGL mode",
            D3D11,
            "GammaMode=XOpenGL\r\nGammaOffset=0.2\r\n",
            vec![
                exact(
                    D3D11,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.200000")],
                ),
                near(
                    ICBIND,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.101000")],
                    7.25446,
                    4.69100,
                    7.71557,
                ),
                exact(
                    OPENGL,
                    &[("UseShaderGamma", "True"), ("GammaOffset", "0.200000")],
                ),
                near(
                    XOPENGL,
                    &[("GammaMultiplier", "1.876250")],
                    7.25446,
                    4.69100,
                    7.71557,
                ),
                near(
                    D3D9,
                    &[("GammaOffset", "-0.099600"), ("Brightness", "0")],
                    7.25446,
                    4.69100,
                    7.71557,
                ),
            ],
        ),
        (
            "ICBIND XOpenGL mode",
            ICBIND,
            "GammaMode=XOpenGL\r\nGammaOffset=0.1\r\n",
            vec![
                exact(
                    D3D11,
                    &[
                        ("GammaMode", "D3D9"),
                        ("GammaOffset", "0.100000"),
                        ("LinearBrightness", "128"),
                        ("Contrast", "128"),
                        ("Saturation", "255"),
                        ("GrayFormula", "1"),
                    ],
                ),
                exact(
                    ICBIND,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.100000")],
                ),
                near(
                    OPENGL,
                    &[("GammaOffset", "0.199000")],
                    7.24984,
                    4.68979,
                    7.73388,
                ),
                exact(XOPENGL, &[("GammaMultiplier", "1.875000")]),
                exact(D3D9, &[("GammaOffset", "-0.100000")]),
            ],
        ),
        (
            "ICBIND DX9 mode, blue offset",
            ICBIND,
            "GammaMode=DX9\r\nGammaOffset=0\r\nGammaOffsetBlue=0.04\r\n",
            vec![
                exact(
                    D3D11,
                    &[
                        ("GammaMode", "D3D9"),
                        ("GammaOffset", "0.350000"),
                        ("GammaOffsetBlue", "0.050000"),
                    ],
                ),
                exact(
                    ICBIND,
                    &[
                        ("GammaMode", "DX9"),
                        ("GammaOffset", "0.000000"),
                        ("GammaOffsetBlue", "0.040000"),
                    ],
                ),
                near(
                    OPENGL,
                    &[
                        ("GammaOffset", "0.422000"),
                        ("GammaOffsetGreen", "0.045000"),
                    ],
                    7.21381,
                    4.65296,
                    7.68563,
                ),
                near(
                    XOPENGL,
                    &[("GammaMultiplier", "2.218750")],
                    1.33063,
                    0.82669,
                    1.78887,
                ),
                exact(
                    D3D9,
                    &[("GammaOffset", "0.000000"), ("GammaOffsetBlue", "0.020000")],
                ),
            ],
        ),
        (
            "OpenGL shader gamma",
            OPENGL,
            "UseShaderGamma=True\r\nGammaOffset=0.1\r\n",
            vec![
                exact(
                    D3D11,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.100000")],
                ),
                near(
                    ICBIND,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "-0.012000")],
                    7.23683,
                    4.69039,
                    7.70667,
                ),
                exact(OPENGL, &[("GammaOffset", "0.100000")]),
                near(
                    XOPENGL,
                    &[("GammaMultiplier", "1.735000")],
                    7.23683,
                    4.69039,
                    7.70667,
                ),
                near(
                    D3D9,
                    &[("GammaOffset", "-0.144800")],
                    7.23683,
                    4.69039,
                    7.70667,
                ),
            ],
        ),
        (
            "OpenGL without shader gamma",
            OPENGL,
            "UseShaderGamma=False\r\n",
            vec![
                exact(
                    D3D11,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.428571")],
                ),
                near(
                    ICBIND,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.357000")],
                    7.22134,
                    4.65781,
                    7.69850,
                ),
                exact(
                    OPENGL,
                    &[("UseShaderGamma", "True"), ("GammaOffset", "0.428571")],
                ),
                near(
                    XOPENGL,
                    &[("GammaMultiplier", "2.196250")],
                    7.22134,
                    4.65781,
                    7.69850,
                ),
                near(
                    D3D9,
                    &[("GammaOffset", "0.002800")],
                    7.22134,
                    4.65781,
                    7.69850,
                ),
            ],
        ),
        (
            "XOpenGL",
            XOPENGL,
            "GammaMultiplier=1.75\r\n",
            vec![
                exact(D3D11, &[("GammaMode", "D3D9"), ("GammaOffset", "0.000000")]),
                exact(
                    ICBIND,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.000000")],
                ),
                near(
                    OPENGL,
                    &[("GammaOffset", "0.111000")],
                    7.25843,
                    4.69529,
                    7.74445,
                ),
                exact(XOPENGL, &[("GammaMultiplier", "1.750000")]),
                exact(D3D9, &[("GammaOffset", "-0.140000")]),
            ],
        ),
        (
            "Direct3D 9 ramp, Brightness 10",
            D3D9,
            "GammaOffset=0\r\nBrightness=10\r\nUseShaderGamma=Never\r\n",
            vec![
                near(
                    D3D11,
                    &[
                        ("GammaMode", "D3D9"),
                        ("GammaOffset", "0.321000"),
                        ("LinearBrightness", "134"),
                    ],
                    0.66905,
                    0.36766,
                    1.89556,
                ),
                near(
                    ICBIND,
                    &[("GammaMode", "XOpenGL"), ("GammaOffset", "0.577000")],
                    40.06849,
                    2.61345,
                    40.06849,
                ),
                near(
                    OPENGL,
                    &[("GammaOffset", "0.545000")],
                    40.06849,
                    5.02367,
                    40.06849,
                ),
                near(
                    XOPENGL,
                    &[("GammaMultiplier", "2.471250")],
                    40.06849,
                    2.61345,
                    40.06849,
                ),
                exact(D3D9, &[("GammaOffset", "0.000000"), ("Brightness", "10")]),
            ],
        ),
    ]
}

#[test]
fn the_tone_matrix_at_brightness_0_7() {
    let b = 0.7;
    for (name, source, lines, cells) in matrix() {
        let t = tone_of(source, b, lines);
        let src = tone::source(&t);
        let written = tone::write(&t, tone::written_b(t.b), D3d9Gamma::Ramp);
        // Vulkan gets exactly Direct3D 11's keys.
        assert_eq!(written[0].keys, written[1].keys, "{name}");
        for cell in cells {
            let w = written.iter().find(|w| w.renderer == cell.target).unwrap();
            let at = format!("{name} -> {}", cell.target.name());
            for (k, v) in cell.keys {
                assert_eq!(key(w, k), Some(*v), "{at}: {k}");
            }
            for ch in ["GammaOffsetRed", "GammaOffsetGreen", "GammaOffsetBlue"] {
                if !cell.keys.iter().any(|(k, _)| *k == ch) {
                    if let Some(v) = key(w, ch) {
                        assert_eq!(v, "0.000000", "{at}: {ch}");
                    }
                }
            }
            // The module's numbers, and the same from the decoders above.
            let (max, mean) = diff(&decode(cell.target, w, tone::written_b(b)), &src);
            assert!(
                (max - w.max).abs() < 1e-6 && (mean - w.mean).abs() < 1e-6,
                "{at}"
            );
            if cell.max == 0.0 {
                assert!(w.exact(), "{at}: {} / {}", w.max, w.mean);
                assert!(cell.design_max == 0.0);
            } else {
                assert!(!w.exact(), "{at}");
                assert!((w.max - cell.max).abs() < 1e-4, "{at}: max {}", w.max);
                assert!((w.mean - cell.mean).abs() < 1e-4, "{at}: mean {}", w.mean);
                assert!(w.max <= cell.design_max + 1e-4, "{at}");
            }
        }
    }
}

#[test]
fn colour_controls_before_the_curve() {
    // Direct3D 11 XOpenGL mode with LinearBrightness 140 and Contrast 160.
    let t = tone_of(
        D3D11,
        0.7,
        "GammaMode=XOpenGL\r\nGammaOffset=0.2\r\nLinearBrightness=140\r\nContrast=160\r\n",
    );
    let written = tone::write(&t, 0.7, D3d9Gamma::Ramp);
    let by = |r| written.iter().find(|w| w.renderer == r).unwrap();
    assert!(by(D3D11).exact() && by(VULKAN).exact());
    assert_eq!(key(by(D3D11), "LinearBrightness"), Some("140"));
    assert_eq!(key(by(D3D11), "Contrast"), Some("160"));
    // Direct3D 9 rounds the lift to its integer first: 12/127·0.9·255 = 21.7.
    assert_eq!(key(by(D3D9), "Brightness"), Some("22"));
    // Nobody else has contrast: nearest, and never worse than the design's
    // numbers (ICBIND 57.64921, OpenGL 50.86713, XOpenGL 57.64921,
    // Direct3D 9 53.75995).
    for (r, design) in [
        (ICBIND, 57.64921),
        (OPENGL, 50.86713),
        (XOPENGL, 57.64921),
        (D3D9, 53.75995),
    ] {
        assert!(!by(r).exact(), "{}", r.name());
        assert!(by(r).max <= design + 1e-4, "{} {}", r.name(), by(r).max);
    }
}

#[test]
fn linear_brightness_into_direct3d_9() {
    // B = 1, k = 2. Direct3D 9's lift stops at ±50/255.
    for (lb, brightness) in [(155, 49), (156, 50), (183, 50), (255, 50), (100, -50)] {
        let t = tone_of(
            D3D11,
            1.0,
            &format!("GammaMode=D3D9\r\nGammaOffset=0\r\nLinearBrightness={lb}\r\n"),
        );
        let w = tone::write(&t, 1.0, D3d9Gamma::Ramp)
            .into_iter()
            .find(|w| w.renderer == D3D9)
            .unwrap();
        assert_eq!(
            key(&w, "Brightness"),
            Some(brightness.to_string().as_str()),
            "{lb}"
        );
        let (max, _) = diff(&decode(D3D9, &w, 1.0), &tone::source(&t));
        assert!((max - w.max).abs() < 1e-6);
    }
}

#[test]
fn asymmetric_channels_cross_opengl_s_green_blue_swap_both_ways() {
    // Direct3D 11 at B = 0.5 (no lift), k = 1.1, 1.2, 1.3 -> OpenGL: the
    // green exponent goes into GammaOffsetBlue and blue's into Green.
    let t = tone_of(
        D3D11,
        0.5,
        "GammaMode=D3D9\r\nGammaOffsetRed=0.1\r\nGammaOffsetGreen=0.2\r\nGammaOffsetBlue=0.3\r\n",
    );
    let written = tone::write(&t, 0.5, D3d9Gamma::Ramp);
    let ogl = written.iter().find(|w| w.renderer == OPENGL).unwrap();
    assert!(ogl.exact());
    assert_eq!(key(ogl, "GammaOffset"), Some("0.100000"));
    assert_eq!(key(ogl, "GammaOffsetRed"), Some("0.000000"));
    assert_eq!(key(ogl, "GammaOffsetGreen"), Some("0.200000"));
    assert_eq!(key(ogl, "GammaOffsetBlue"), Some("0.100000"));
    for w in &written {
        let (max, _) = diff(&decode(w.renderer, w, 0.5), &tone::source(&t));
        assert!((max - w.max).abs() < 1e-6, "{}", w.renderer.name());
    }
    // And back: those OpenGL keys draw green 1.2 and blue 1.3.
    let t = tone_of(
        OPENGL,
        0.5,
        "UseShaderGamma=True\r\nGammaOffset=0.1\r\nGammaOffsetGreen=0.2\r\nGammaOffsetBlue=0.1\r\n",
    );
    let k = t.curve.k();
    assert!((k[0] - 1.1).abs() + (k[1] - 1.2).abs() + (k[2] - 1.3).abs() < 1e-12);
    let d3d11 = tone::write(&t, 0.5, D3d9Gamma::Ramp)
        .into_iter()
        .find(|w| w.renderer == D3D11)
        .unwrap();
    assert!(d3d11.exact());
    assert_eq!(key(&d3d11, "GammaOffset"), Some("0.100000"));
    assert_eq!(key(&d3d11, "GammaOffsetGreen"), Some("0.100000"));
    assert_eq!(key(&d3d11, "GammaOffsetBlue"), Some("0.200000"));
    // ICBIND has no swap: R, G, B in order.
    let icb = tone::write(&t, 0.5, D3d9Gamma::Ramp)
        .into_iter()
        .find(|w| w.renderer == ICBIND)
        .unwrap();
    assert!(icb.exact());
    assert_eq!(key(&icb, "GammaMode"), Some("DX9"));
    assert_eq!(key(&icb, "GammaOffsetGreen"), Some("0.080000"));
    assert_eq!(key(&icb, "GammaOffsetBlue"), Some("0.160000"));
}

#[test]
fn saturation_and_grey_formula_go_raw_between_direct3d_11_and_vulkan_only() {
    for (source, target) in [(D3D11, VULKAN), (VULKAN, D3D11)] {
        for lines in [
            "Saturation=0\r\n",
            "Saturation=100\r\nGrayFormula=2\r\n",
            "Saturation=0\r\nGrayFormula=0\r\nContrast=128\r\n",
        ] {
            let t = tone_of(source, 0.5, lines);
            let out = write::tone(&t, D3d9Gamma::Ramp);
            let raw = t.raw11.unwrap();
            assert_eq!(
                value(&out, target, "Saturation"),
                Some(raw.saturation.to_string().as_str())
            );
            assert_eq!(
                value(&out, target, "GrayFormula"),
                Some(raw.gray.to_string().as_str())
            );
            assert_eq!(
                value(&out, source, "Saturation"),
                Some(raw.saturation.to_string().as_str())
            );
            for r in [ICBIND, OPENGL, XOPENGL, D3D9] {
                assert_eq!(value(&out, r, "Saturation"), None);
            }
            // Saturation is colour only: the grey picture is the same.
            assert!(!out.close.iter().any(|(r, _)| *r == VULKAN || *r == D3D11));
        }
    }
}

#[test]
fn bloom_from_either_into_both() {
    for source in [D3D11, VULKAN] {
        let l = look(source, 0.5, "Bloom=True\r\nBloomAmount=200\r\n");
        assert_eq!(
            l.bloom,
            Unit::Read(Bloom {
                on: true,
                amount: 200
            })
        );
        let out = write::bloom(Bloom {
            on: true,
            amount: 200,
        });
        for r in [D3D11, VULKAN] {
            assert_eq!(value(&out, r, "Bloom"), Some("True"));
            assert_eq!(value(&out, r, "BloomAmount"), Some("200"));
        }
        assert_eq!(out.sets.len(), 4);
    }
    assert_eq!(look(OPENGL, 0.5, "").bloom, Unit::Absent);
    assert_eq!(
        look(D3D11, 0.5, "").bloom,
        Unit::Read(Bloom {
            on: false,
            amount: 128
        })
    );
}

#[test]
fn direct3d_9_ramp_and_shader_sources() {
    let shader = "UseFragmentProgram=True\r\nUseShaderGamma=Always\r\n";
    // A lift of 0 or more draws the same on both paths.
    let ramp = tone_of(D3D9, 0.5, "Brightness=10\r\n");
    let shaded = tone_of(D3D9, 0.5, &format!("{shader}Brightness=10\r\n"));
    assert_eq!(ramp, shaded);
    // A negative lift on the shader path folds dark shades up: not read.
    assert_eq!(
        look(D3D9, 0.5, &format!("{shader}Brightness=-10\r\n")).tone,
        Unit::Unreadable
    );
    // On the ramp it is clamped: read.
    assert!(matches!(
        look(D3D9, 0.5, "Brightness=-10\r\n").tone,
        Unit::Read(_)
    ));
    // B + GammaOffset <= 0: the ramp is not set at all; the shader uses 0.1.
    assert_eq!(
        look(D3D9, 0.3, "GammaOffset=-0.3\r\n").tone,
        Unit::Unreadable
    );
    let t = tone_of(D3D9, 0.3, &format!("{shader}GammaOffset=-0.3\r\n"));
    assert!((t.curve.k()[0] - 0.25).abs() < 1e-12);
    // Non-fullscreen follows StartupFullscreen (True in these files).
    let nf = "UseFragmentProgram=True\r\nUseShaderGamma=Non-fullscreen\r\nGammaOffset=-0.3\r\n";
    assert_eq!(look(D3D9, 0.3, nf).tone, Unit::Unreadable);
    // The old numeric form of UseShaderGamma reads the same.
    let numeric = "UseFragmentProgram=True\r\nUseShaderGamma=2\r\nGammaOffset=-0.3\r\n";
    assert!(matches!(look(D3D9, 0.3, numeric).tone, Unit::Read(_)));
}

#[test]
fn the_tone_domain() {
    // Direct3D 11 lift mode: s = -1.5 has a negative exponent, s = -2 is 1.
    assert_eq!(
        look(D3D11, 0.5, "GammaMode=XOpenGL\r\nGammaOffset=-1.5\r\n").tone,
        Unit::Unreadable
    );
    assert_eq!(
        look(D3D11, 0.5, "GammaMode=XOpenGL\r\nGammaOffset=-1\r\n").tone,
        Unit::Unreadable
    );
    assert_eq!(
        tone_of(D3D11, 0.5, "GammaMode=XOpenGL\r\nGammaOffset=-2\r\n")
            .curve
            .k(),
        [1.0; 3]
    );
    // ICBIND XOpenGL: G <= 0 is not read; an unknown mode name is ICBIND's
    // default.
    assert_eq!(
        look(ICBIND, 0.5, "GammaOffset=-1\r\n").tone,
        Unit::Unreadable
    );
    assert_eq!(
        tone_of(ICBIND, 0.5, "GammaMode=D3D9\r\nGammaOffset=0.5\r\n").curve,
        Curve::Power([1.5; 3])
    );
    assert_eq!(
        tone_of(ICBIND, 0.5, "GammaMode=None\r\n").curve,
        Curve::Power([1.0; 3])
    );
    // Brightness missing or not a number: not read.
    let no_b = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n[D3D11Drv.D3D11RenderDevice]\r\n";
    let l = super::source::read(&old_file(no_b), D3D11, Profile::Rc7, Platform::Windows);
    assert_eq!(l.tone, Unit::Unreadable);
    // A malformed value is not read; a missing one is the default.
    assert_eq!(
        look(D3D11, 0.5, "GammaOffset=abc\r\n").tone,
        Unit::Unreadable
    );
    assert_eq!(
        look(D3D11, 0.5, "LightMode=Bright\r\n").light,
        Unit::Unreadable
    );
    // 469e RC1-RC3: the XOpenGL gamma mode is not read, D3D9 mode is.
    let rc = |lines: &str| {
        super::source::read(
            &old_file(&ini(D3D11, 0.5, lines)),
            D3D11,
            Profile::Rc7NoClampProof,
            Platform::Windows,
        )
        .tone
    };
    assert_eq!(rc("GammaMode=XOpenGL\r\n"), Unit::Unreadable);
    assert!(matches!(rc("GammaMode=D3D9\r\n"), Unit::Read(_)));
}

#[test]
fn brightness_is_written_unrounded_inside_the_menu_range() {
    for (b, written) in [
        (0.47, "0.470000"),
        (0.2, "0.200000"),
        (1.0, "1.000000"),
        (0.15, "0.200000"),
        (1.2, "1.000000"),
    ] {
        let t = tone_of(XOPENGL, b, "GammaMultiplier=1.75\r\n");
        let out = write::tone(&t, D3d9Gamma::Ramp);
        for client in write::CLIENTS {
            let got = out.sets.iter().find(|s| s.section == client).unwrap();
            assert_eq!(got.value, written, "{b}");
        }
        // Inside the range XOpenGL is exact; outside, every renderer is
        // fitted at the written value and the result is measured.
        let xo = tone::write(&t, tone::written_b(b), D3d9Gamma::Ramp)
            .into_iter()
            .find(|w| w.renderer == XOPENGL)
            .unwrap();
        if (0.2..=1.0).contains(&b) {
            assert!(xo.exact(), "{b}");
        }
    }
}

#[test]
fn identical_channels_fit_as_one() {
    let t = tone_of(D3D9, 0.7, "Brightness=10\r\n");
    for w in tone::write(&t, 0.7, D3d9Gamma::Ramp) {
        if let (Some(r), Some(g), Some(b)) = (
            key(&w, "GammaOffsetRed"),
            key(&w, "GammaOffsetGreen"),
            key(&w, "GammaOffsetBlue"),
        ) {
            assert!(r == g && g == b, "{}", w.renderer.name());
        }
    }
}

// ---- other units -----------------------------------------------------------

#[test]
fn lighting_style_per_renderer() {
    let cases = [
        (
            World::TwoX,
            false,
            ["Normal", "False", "False", "True", "True", "False"],
            0,
        ),
        (
            World::OneX,
            false,
            ["OneXBlending", "True", "True", "True", "True", "True"],
            1,
        ),
        (
            World::TwoX,
            true,
            ["BrighterActors", "False", "False", "True", "False", "False"],
            3,
        ),
        (
            World::FourX,
            false,
            ["Normal", "False", "False", "False", "True", "False"],
            5,
        ),
        (
            World::FourX,
            true,
            [
                "BrighterActors",
                "False",
                "False",
                "False",
                "False",
                "False",
            ],
            8,
        ),
        (
            World::OneX,
            true,
            ["OneXBlending", "True", "True", "True", "False", "True"],
            6,
        ),
    ];
    for (world, bright_actors, want, close) in cases {
        let out = write::light(Light {
            world,
            bright_actors,
        });
        let got = [
            value(&out, D3D11, "LightMode"),
            value(&out, ICBIND, "bOneXLightmaps"),
            value(&out, OPENGL, "OneXBlending"),
            value(&out, XOPENGL, "OneXBlending"),
            value(&out, XOPENGL, "ActorXBlending"),
            value(&out, D3D9, "OneXBlending"),
        ];
        assert_eq!(got.map(Option::unwrap), want, "{world:?} {bright_actors}");
        assert_eq!(value(&out, VULKAN, "LightMode"), Some(want[0]));
        assert_eq!(
            out.close.len(),
            close,
            "{world:?} {bright_actors}: {:?}",
            out.close
        );
    }
    // One line per row, naming the renderers and why.
    let out = write::light(Light {
        world: World::TwoX,
        bright_actors: true,
    });
    assert_eq!(
        out.line().unwrap(),
        "ICBIND, OpenGL and Direct3D 9 have no setting for brighter players, so players are lit like everything else there."
    );
    let out = write::light(Light {
        world: World::OneX,
        bright_actors: false,
    });
    assert_eq!(
        out.line().unwrap(),
        "XOpenGL has no setting for half-bright map lighting, so the map is lit normally there."
    );
    assert_eq!(
        write::light(Light {
            world: World::TwoX,
            bright_actors: false
        })
        .line(),
        None
    );
    // XOpenGL's own names: OneXBlending=True is the others' normal light.
    let l = look(
        XOPENGL,
        0.5,
        "OneXBlending=False\r\nActorXBlending=False\r\n",
    )
    .light;
    assert_eq!(
        l,
        Unit::Read(Light {
            world: World::FourX,
            bright_actors: true
        })
    );
}

/// A request and what each renderer gets: Direct3D 11, ICBIND samples,
/// OpenGL mode and samples, XOpenGL samples, Direct3D 9 samples, lines.
type AaCase = (
    Aa,
    &'static str,
    &'static str,
    (&'static str, Option<&'static str>),
    Option<&'static str>,
    Option<&'static str>,
    usize,
);

#[test]
fn anti_aliasing_counts_per_renderer() {
    // (request, D3D11, ICBIND samples, OpenGL mode/samples, XOpenGL, D3D9, lines)
    let cases: [AaCase; 9] = [
        (Aa::Off, "Off", "1", ("Disabled", None), None, None, 0),
        (
            Aa::Msaa(2),
            "MSAA_2x",
            "2",
            ("MSAA", Some("2")),
            Some("2"),
            Some("2"),
            0,
        ),
        (
            Aa::Msaa(3),
            "MSAA_2x",
            "3",
            ("MSAA", Some("2")),
            Some("3"),
            Some("3"),
            3,
        ),
        (
            Aa::Msaa(4),
            "MSAA_4x",
            "4",
            ("MSAA", Some("4")),
            Some("4"),
            Some("4"),
            0,
        ),
        (
            Aa::Msaa(6),
            "MSAA_4x",
            "6",
            ("MSAA", Some("4")),
            Some("6"),
            Some("6"),
            3,
        ),
        (
            Aa::Msaa(8),
            "MSAA_4x",
            "8",
            ("MSAA", Some("8")),
            Some("8"),
            Some("8"),
            2,
        ),
        (
            Aa::Msaa(32),
            "MSAA_4x",
            "32",
            ("MSAA", Some("16")),
            Some("32"),
            Some("16"),
            4,
        ),
        (
            Aa::PostEdge(true),
            "MSAA_4x",
            "4",
            ("CMAA2", None),
            Some("4"),
            Some("4"),
            5,
        ),
        (
            Aa::Super(2.0),
            "MSAA_4x",
            "1",
            ("SSAA", None),
            Some("4"),
            Some("4"),
            4,
        ),
    ];
    for (a, d3d11, icb, (gl, gl_n), xo, d9, lines) in cases {
        let out = write::aa(a);
        assert_eq!(value(&out, D3D11, "AntialiasMode"), Some(d3d11), "{a:?}");
        assert_eq!(value(&out, VULKAN, "AntialiasMode"), Some(d3d11), "{a:?}");
        assert_eq!(value(&out, ICBIND, "NumAASamples"), Some(icb), "{a:?}");
        assert_eq!(value(&out, OPENGL, "AntiAliasingMode"), Some(gl), "{a:?}");
        assert_eq!(value(&out, OPENGL, "NumAASamples"), gl_n, "{a:?}");
        assert_eq!(
            value(&out, XOPENGL, "UseAA"),
            Some(if xo.is_some() { "True" } else { "False" })
        );
        assert_eq!(value(&out, XOPENGL, "NumAASamples"), xo, "{a:?}");
        assert_eq!(value(&out, D3D9, "NumAASamples"), d9, "{a:?}");
        assert_eq!(out.close.len(), lines, "{a:?}: {:?}", out.close);
    }
    // ICBIND's own scale comes over as it is.
    let out = write::aa(Aa::Super(1.5));
    assert_eq!(value(&out, ICBIND, "ResolutionScale"), Some("1.500000"));
    assert_eq!(value(&out, OPENGL, "AntiAliasingMode"), Some("SSAA"));
    // Read side: OpenGL's non-power-of-two count becomes 2, as OpenGL does.
    assert_eq!(
        look(OPENGL, 0.5, "AntiAliasingMode=MSAA\r\nNumAASamples=6\r\n").aa,
        Unit::Read(Aa::Msaa(2))
    );
    // An OpenGL before 469f with no UseAA: not read.
    let pre = |lines: &str| {
        super::source::read(
            &old_file(&ini(OPENGL, 0.5, lines)),
            OPENGL,
            Profile::OpenGlPre469f,
            Platform::Windows,
        )
        .aa
    };
    assert_eq!(pre(""), Unit::Unreadable);
    assert_eq!(
        pre("UseAA=True\r\nNumAASamples=8\r\n"),
        Unit::Read(Aa::Msaa(8))
    );
}

#[test]
fn texture_filtering_per_renderer() {
    let out = write::filter(Filter {
        af: 16.0,
        trilinear: true,
        off: false,
    });
    assert_eq!(value(&out, D3D11, "MaxAnisotropy"), None);
    assert_eq!(value(&out, ICBIND, "NumAFSamples"), Some("16"));
    assert_eq!(value(&out, OPENGL, "MaxAnisotropy"), Some("16"));
    assert_eq!(value(&out, XOPENGL, "MaxAnisotropy"), Some("16.000000"));
    assert_eq!(value(&out, D3D9, "MaxAnisotropy"), Some("16"));
    assert!(out.close.is_empty());
    // Off and no blending: ICBIND and OpenGL can't.
    let out = write::filter(Filter {
        af: 2.5,
        trilinear: false,
        off: true,
    });
    assert_eq!(value(&out, OPENGL, "ForceNoSmooth"), Some("True"));
    assert_eq!(value(&out, XOPENGL, "NoFiltering"), Some("True"));
    assert_eq!(value(&out, XOPENGL, "MaxAnisotropy"), Some("2.500000"));
    assert_eq!(value(&out, D3D9, "UseTrilinear"), Some("False"));
    assert_eq!(
        out.line().unwrap(),
        "ICBIND can't turn texture filtering off. \
         ICBIND and OpenGL always blend between texture detail levels. \
         ICBIND, OpenGL and Direct3D 9 take only whole numbers for anisotropic filtering, so the closest is used. \
         XOpenGL always blends between texture detail levels while anisotropic filtering is on."
    );
    // XOpenGL turns blending on with anisotropic filtering: not exact when
    // the old renderer had it off; exact when it was on.
    let out = write::filter(Filter {
        af: 8.0,
        trilinear: false,
        off: false,
    });
    assert!(out.close.contains(&(XOPENGL, write::Why::BlendWithAf)));
    let out = write::filter(Filter {
        af: 8.0,
        trilinear: true,
        off: false,
    });
    assert!(out.close.is_empty());
    // Direct3D 11 has no setting: read as its fixed 8x.
    assert_eq!(
        look(D3D11, 0.5, "").filter,
        Unit::Read(Filter {
            af: 8.0,
            trilinear: true,
            off: false
        })
    );
}

// ---- never written ---------------------------------------------------------

/// Every value the look can write, over a spread of old settings of every
/// renderer.
fn every_out() -> Vec<Out> {
    let tones = [
        "", "GammaOffset=0.3\r\n", "GammaMode=XOpenGL\r\nGammaOffset=0.2\r\nGammaOffsetRed=0.1\r\n",
        "GammaMode=DX9\r\nGammaOffsetBlue=0.1\r\n", "UseShaderGamma=True\r\nGammaOffsetGreen=0.3\r\n",
        "Brightness=20\r\nUseShaderGamma=Always\r\nUseFragmentProgram=True\r\n", "Saturation=0\r\nContrast=200\r\nLinearBrightness=90\r\n",
        "Bloom=True\r\nLightMode=BrighterActors\r\nAntialiasMode=MSAA_4x\r\n",
        "OneXBlending=False\r\nActorXBlending=False\r\nUseAA=True\r\nNumAASamples=8\r\nMaxAnisotropy=16\r\nNoFiltering=True\r\n",
        "ResolutionScale=1.5\r\nNumAFSamples=4\r\nbOneXLightmaps=True\r\n", "ResolutionScale=0.5\r\n",
        "AntiAliasingMode=CMAA2\r\nForceNoSmooth=True\r\n", "AntiAliasingMode=SSAA\r\n",
    ];
    let mut outs = Vec::new();
    for r in Renderer::ALL {
        for b in [0.3, 0.5, 0.9] {
            for lines in tones {
                for d3d9 in [D3d9Gamma::Ramp, D3d9Gamma::Shader] {
                    for (_, _, u) in units(&look(r, b, lines), d3d9) {
                        if let Unit::Read(out) = u {
                            outs.push(out);
                        }
                    }
                }
            }
        }
    }
    outs
}

#[test]
fn nothing_the_look_writes_is_on_the_never_list() {
    let outs = every_out();
    assert!(outs.len() > 300);
    let mut keys = std::collections::BTreeSet::new();
    for out in &outs {
        for s in &out.sets {
            assert!(!never(s.section, s.key), "[{}] {}", s.section, s.key);
            keys.insert((s.section, s.key));
        }
    }
    // The never list itself holds the keys the import must never write.
    for (section, key) in [
        ("D3D9Drv.D3D9RenderDevice", "UseShaderGamma"),
        ("XOpenGLDrv.XOpenGLRenderDevice", "ReduceMouseLag"),
        ("OpenGLDrv.OpenGLRenderDevice", "SwapInterval"),
        ("OpenGLDrv.OpenGLRenderDevice", "RequestDoubleBuffer"),
        ("OpenGLDrv.OpenGLRenderDevice", "MinDepthBits"),
        ("OpenGLDrv.OpenGLRenderDevice", "FramebufferBpc"),
        ("D3D11Drv.D3D11RenderDevice", "LODBias"),
        ("D3D9Drv.D3D9RenderDevice", "MaxLogTextureSize"),
        ("ICBINDx11Drv.ICBINDx11RenderDevice", "VSyncMode"),
        ("VulkanDrv.VulkanRenderDevice", "HighDetailActors"),
        ("XOpenGLDrv.XOpenGLRenderDevice", "DetailMax"),
        ("WinDrv.WindowsClient", "TextureDetail"),
        ("WinDrv.WindowsClient", "StartupFullscreen"),
        ("Engine.Engine", "GameRenderDevice"),
    ] {
        assert!(never(section, key), "{key}");
    }
    assert!(!never("WinDrv.WindowsClient", "Brightness"));
    assert!(!never("OpenGLDrv.OpenGLRenderDevice", "UseShaderGamma"));
    // Every key written lives in a renderer or client section.
    assert!(keys
        .iter()
        .all(|(s, _)| Renderer::from_section(s).is_some() || write::CLIENTS.contains(s)));
}

// ---- builds ----------------------------------------------------------------

fn build_of(file: &str, md5: &str) -> Option<&'static Build> {
    BUILDS
        .iter()
        .find(|b| b.file.eq_ignore_ascii_case(file) && b.md5 == md5)
}

#[test]
fn the_table_has_the_builds_of_the_installs_on_this_pc() {
    // MD5s of the RC7 64-bit Windows DLLs the launcher installs, the 469e
    // release DLLs and the RC7 Linux amd64 libraries.
    let rc7 = [
        ("D3D11DRV.DLL", "616e57d115ba052f2fb64b2f309bbf65"),
        ("D3D9DRV.DLL", "826f9929800a0d6f585748cb8ce68c26"),
        ("ICBINDX11DRV.DLL", "21a737f55d243a52baca1d4ab3a0fa0b"),
        ("OPENGLDRV.DLL", "a6b3e4fef06893ac42e8d6a479631f48"),
        ("VULKANDRV.DLL", "363e7ec7cb98a14b852156e7f08b5a97"),
        ("XOPENGLDRV.DLL", "93b23f7736e5eb236d18719c0c272a3c"),
    ];
    for (file, md5) in rc7 {
        let b = build_of(file, md5).unwrap();
        assert_eq!(b.ident, "UT v469f - RC7 - 64-bit");
        assert_eq!(
            (b.arch, b.platform, b.profile),
            (Arch::X64, Platform::Windows, Profile::Rc7)
        );
    }
    let e = [
        (
            "D3D11DRV.DLL",
            "fd84001aae82268b1db83cf3b8eeba3a",
            Profile::Rc7,
        ),
        (
            "OPENGLDRV.DLL",
            "9dc3561ce93290c903f51fc43c98f971",
            Profile::OpenGlPre469f,
        ),
        (
            "XOPENGLDRV.DLL",
            "0dde1d98a97188509200e0a8566c99c4",
            Profile::Rc7,
        ),
    ];
    for (file, md5, profile) in e {
        let b = build_of(file, md5).unwrap();
        assert_eq!(
            (b.ident, b.arch, b.profile),
            ("UT v469e Release", Arch::X86, profile)
        );
    }
    let linux = build_of("OPENGLDRV.SO", "75b40b28bfc7e3a11a9b3e4cdd09410e").unwrap();
    assert_eq!((linux.platform, linux.arch), (Platform::Linux, Arch::X64));
    // A self-built Vulkan library is no known build.
    assert!(BUILDS
        .iter()
        .all(|b| b.md5 != "cfc3a652011d291acc51232967006311"));
    // Only 469f has 64-bit Windows builds.
    assert!(BUILDS
        .iter()
        .filter(|b| b.platform == Platform::Windows && b.arch != Arch::X86)
        .all(|b| b.ident.starts_with("UT v469f")));
    // XOpenGL of 469b and 469c used other gamma formulas.
    assert!(!BUILDS
        .iter()
        .any(|b| b.renderer == XOPENGL && (b.ident.contains("469b") || b.ident.contains("469c"))));
    // 469e RC1-RC3 Direct3D 11 can't prove the clamp; RC4 has it.
    assert!(BUILDS.iter().any(|b| b.renderer == D3D11
        && b.ident == "UT v469e - RC2"
        && b.profile == Profile::Rc7NoClampProof));
    assert!(BUILDS
        .iter()
        .any(|b| b.renderer == D3D11 && b.ident == "UT v469e - RC4" && b.profile == Profile::Rc7));
}

// ---- finding the build -----------------------------------------------------

/// A made-up build of Direct3D 11 for `bytes` (one of [`BIN32`], [`BIN64`]).
fn fake(bytes: &[u8], ident: &'static str, profile: Profile) -> Build {
    let md5 = if bytes == BIN32 { MD5_32 } else { MD5_64 };
    assert_eq!(super::md5::hex(bytes), md5);
    Build {
        renderer: D3D11,
        file: "D3D11DRV.DLL",
        size: bytes.len() as u64,
        md5,
        ident,
        platform: Platform::Windows,
        arch: Arch::X86,
        profile,
    }
}

const BIN32: &[u8] = b"a 32-bit D3D11Drv.dll";
const BIN64: &[u8] = b"a 64-bit D3D11Drv.dll";
const MD5_32: &str = "02cf161ae19755a2231931e25347eedd";
const MD5_64: &str = "30ded5588cc94a76e903fa65531573aa";

fn with_table<T>(builds: Vec<Build>, f: impl FnOnce() -> T) -> T {
    super::TEST_BUILDS.set(Some(builds));
    let out = f();
    super::TEST_BUILDS.set(None);
    out
}

/// An old UT99 folder `<dir>/Old` with `System` and `System64`, the
/// settings files in `ini_in` (`System` or `System64`).
fn old_with(
    dir: &Path,
    ini_in: &str,
    system: Option<&[u8]>,
    system64: Option<&[u8]>,
) -> std::path::PathBuf {
    let old = dir.join("Old");
    for d in ["System", "System64"] {
        fs::create_dir_all(old.join(d)).unwrap();
    }
    fs::write(
        old.join(ini_in).join("UnrealTournament.ini"),
        ini(D3D11, 0.5, "GammaOffset=0.3\r\n"),
    )
    .unwrap();
    if let Some(b) = system {
        fs::write(old.join("System/D3D11Drv.dll"), b).unwrap();
    }
    if let Some(b) = system64 {
        fs::write(old.join("System64/D3D11Drv.dll"), b).unwrap();
    }
    old
}

fn found_ident(picked: &Path, install: &Path) -> Result<&'static str, Skip> {
    let old = read_folder(picked, install).unwrap();
    let p = super::prepare_known(&old);
    match p.outcome.unwrap() {
        Ok(_) => Ok(p.found.unwrap().ident),
        Err(skip) => Err(skip),
    }
}

fn install_in(dir: &Path) -> std::path::PathBuf {
    let install = dir.join("Launcher");
    fs::create_dir_all(&install).unwrap();
    install
}

#[test]
fn the_binary_beside_the_settings_decides() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    let table = vec![
        fake(BIN32, "UT v469f - RC7", Profile::Rc7),
        fake(BIN64, "UT v469e - RC2", Profile::Rc7NoClampProof),
    ];
    with_table(table, || {
        // Settings in System: System's binary.
        let old = old_with(dir.path(), "System", Some(BIN32), Some(BIN64));
        assert_eq!(found_ident(&old, &install), Ok("UT v469f - RC7"));
        // Settings only in System64: System64's binary.
        fs::remove_file(old.join("System/UnrealTournament.ini")).unwrap();
        fs::write(
            old.join("System64/UnrealTournament.ini"),
            ini(D3D11, 0.5, ""),
        )
        .unwrap();
        assert_eq!(found_ident(&old, &install), Ok("UT v469e - RC2"));
    });
}

#[test]
fn binaries_of_different_formulas_and_no_binary_beside_the_settings_skip_the_look_only() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    // Nothing next to the settings in System; System64 has a Windows and a
    // Linux file of the renderer.
    let old = old_with(dir.path(), "System", None, Some(BIN32));
    fs::write(old.join("System64/D3D11Drv.so"), BIN64).unwrap();
    let so = |profile| Build {
        file: "D3D11DRV.SO",
        platform: Platform::Linux,
        ..fake(BIN64, "UT v469f - RC7 - Linux amd64", profile)
    };
    // The same formulas: no skip.
    with_table(
        vec![
            fake(BIN32, "UT v469f - RC7", Profile::Rc7),
            so(Profile::Rc7),
        ],
        || {
            assert_eq!(found_ident(&old, &install), Ok("UT v469f - RC7"));
        },
    );
    // Different formulas: can't tell.
    with_table(
        vec![
            fake(BIN32, "UT v469f - RC7", Profile::Rc7),
            so(Profile::Rc7NoClampProof),
        ],
        || assert_eq!(found_ident(&old, &install), Err(Skip::Ambiguous)),
    );
}

#[test]
fn unknown_missing_and_old_renderers() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    with_table(vec![fake(BIN32, "UT v469f - RC7", Profile::Rc7)], || {
        let old = old_with(dir.path(), "System", Some(b"something else"), None);
        assert_eq!(found_ident(&old, &install), Err(Skip::Unknown));
        fs::remove_file(old.join("System/D3D11Drv.dll")).unwrap();
        assert_eq!(found_ident(&old, &install), Err(Skip::NoBinary));
        fs::write(
            old.join("System/UnrealTournament.ini"),
            "[Engine.Engine]\r\nGameRenderDevice=GlideDrv.GlideRenderDevice\r\n",
        )
        .unwrap();
        assert_eq!(found_ident(&old, &install), Err(Skip::OldRenderer));
    });
}

#[test]
fn an_unusable_binary_beside_the_settings_is_not_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    with_table(vec![fake(BIN64, "UT v469f - RC7", Profile::Rc7)], || {
        // Too large to be a renderer; System64's known file doesn't decide.
        let old = old_with(dir.path(), "System", None, Some(BIN64));
        let big = fs::File::create(old.join("System/D3D11Drv.dll")).unwrap();
        big.set_len(super::MAX_BINARY_BYTES + 1).unwrap();
        assert_eq!(found_ident(&old, &install), Err(Skip::Unknown));
    });
}

#[cfg(unix)]
#[test]
fn a_pipe_named_like_the_renderer_is_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    let old = old_with(dir.path(), "System", None, None);
    let made = std::process::Command::new("mkfifo")
        .arg(old.join("System/D3D11Drv.dll"))
        .status()
        .unwrap();
    assert!(made.success());
    // Returns at once (opening a pipe would wait for a writer).
    assert_eq!(found_ident(&old, &install), Err(Skip::Unknown));
}

#[cfg(unix)]
#[test]
fn a_link_is_followed_only_inside_the_picked_folder() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    fs::write(dir.path().join("elsewhere.dll"), BIN32).unwrap();
    with_table(vec![fake(BIN32, "UT v469f - RC7", Profile::Rc7)], || {
        let old = old_with(dir.path(), "System", None, Some(BIN32));
        let link = old.join("System/D3D11Drv.dll");
        std::os::unix::fs::symlink(dir.path().join("elsewhere.dll"), &link).unwrap();
        // Out of the folder: refused, and System64 doesn't decide instead.
        assert_eq!(found_ident(&old, &install), Err(Skip::Unknown));
        // Inside it (a backup folder of the same install): followed.
        fs::create_dir(old.join("Backup")).unwrap();
        fs::write(old.join("Backup/D3D11Drv.dll"), BIN32).unwrap();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(old.join("Backup/D3D11Drv.dll"), &link).unwrap();
        assert_eq!(found_ident(&old, &install), Ok("UT v469f - RC7"));
    });
}

#[test]
fn only_the_active_renderer_counts() {
    // A Direct3D 9 install with a tuned Direct3D 11 section: Direct3D 9's
    // look.
    let text = format!(
        "{}\r\n[D3D11Drv.D3D11RenderDevice]\r\nGammaOffset=0.9\r\nBloom=True\r\nLightMode=OneXBlending\r\n",
        ini(D3D9, 0.5, "GammaOffset=0.1\r\n")
    );
    let file = old_file(&text);
    assert_eq!(super::source::active(&file), Some(Ok(D3D9)));
    let l = super::source::read(&file, D3D9, Profile::Rc7, Platform::Windows);
    assert_eq!(l.bloom, Unit::Absent);
    assert_eq!(
        l.light,
        Unit::Read(Light {
            world: World::TwoX,
            bright_actors: false
        })
    );
    let Unit::Read(t) = l.tone else { panic!() };
    assert!((t.curve.k()[0] - 1.5).abs() < 1e-12);
}

// ---- real installs ---------------------------------------------------------

/// Real UT99 folders named by `IMPORT_REAL_OLD` (separated by `;`): which
/// build each renderer file is, and what the look reads. Counts and build
/// names only, never values.
#[cfg(unix)]
#[test]
#[ignore = "reads real folders named by environment variables"]
fn real_installs_in_counts() {
    let roots = std::env::var("IMPORT_REAL_OLD").expect("IMPORT_REAL_OLD");
    let dir = tempfile::tempdir().unwrap();
    for root in roots.split(';').filter(|r| !r.is_empty()) {
        println!("== {root}");
        let system = Path::new(root).join("System");
        let Ok(entries) = fs::read_dir(&system) else {
            println!("   not here");
            continue;
        };
        let mut names: Vec<_> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            let upper = name.to_ascii_uppercase();
            if !(upper.ends_with(".DLL") || upper.ends_with(".SO")) {
                continue;
            }
            if !Renderer::ALL
                .iter()
                .any(|r| upper.starts_with(&format!("{}.", r.package().to_ascii_uppercase())))
            {
                continue;
            }
            let bytes = fs::read(system.join(&name)).unwrap();
            let md5 = super::md5::hex(&bytes);
            let hit = BUILDS
                .iter()
                .find(|b| b.file == upper && b.md5 == md5 && b.size == bytes.len() as u64);
            println!(
                "   {name}: {}",
                hit.map_or("unknown".to_string(), |b| format!(
                    "{} ({:?})",
                    b.ident, b.profile
                ))
            );
        }
        let Ok(old) = read_folder(Path::new(root), dir.path()) else {
            println!("   no settings");
            continue;
        };
        let p = prepare(&old, BUILDS);
        match p.outcome {
            None => println!("   no renderer named"),
            Some(Err(skip)) => println!(
                "   look skipped: {}",
                skip.sentence(crate::ut99::import::read::Source::Folder)
            ),
            Some(Ok(look)) => {
                println!(
                    "   active: {} via {}",
                    look.renderer.name(),
                    p.found.unwrap().ident
                );
                for (id, _, u) in units(&look, D3d9Gamma::Ramp) {
                    match u {
                        Unit::Read(out) => println!(
                            "   {id}: {} values, {} close lines",
                            out.sets.len(),
                            out.close.len()
                        ),
                        Unit::Absent => println!("   {id}: absent"),
                        Unit::Unreadable => println!("   {id}: unreadable"),
                    }
                }
                if let Unit::Read(t) = look.tone {
                    for w in tone::write(&t, tone::written_b(t.b), D3d9Gamma::Ramp) {
                        if !w.exact() {
                            println!(
                                "   tone into {}: nearest {:.5} / {:.5}",
                                w.renderer.name(),
                                w.max,
                                w.mean
                            );
                        }
                    }
                }
            }
        }
    }
}

// ---- build-specific edge cases -------------------------------------------------

#[test]
fn direct3d_9_before_469e_always_uses_the_ramp() {
    let lines = "UseFragmentProgram=True\r\nUseShaderGamma=Always\r\nBrightness=-10\r\n";
    let read = |profile| {
        super::source::read(
            &old_file(&ini(D3D9, 0.5, lines)),
            D3D9,
            profile,
            Platform::Windows,
        )
        .tone
    };
    // 469e: the shader path with a negative lift is not read.
    assert_eq!(read(Profile::Rc7), Unit::Unreadable);
    // 469d: the key means nothing; the ramp clamps the lift.
    assert!(matches!(read(Profile::D3d9Pre469e), Unit::Read(_)));
    // And B + GammaOffset <= 0 on the ramp is not read, whatever the key.
    let off = |profile| {
        super::source::read(
            &old_file(&ini(
                D3D9,
                0.3,
                "UseFragmentProgram=True\r\nUseShaderGamma=Always\r\nGammaOffset=-0.3\r\n",
            )),
            D3D9,
            profile,
            Platform::Windows,
        )
        .tone
    };
    assert!(matches!(off(Profile::Rc7), Unit::Read(_)));
    assert_eq!(off(Profile::D3d9Pre469e), Unit::Unreadable);
    // The table gives 469b-469d Direct3D 9 that profile.
    assert!(BUILDS
        .iter()
        .filter(|b| b.renderer == D3D9)
        .all(|b| (b.profile == Profile::D3d9Pre469e)
            == ["469b", "469c", "469d"].iter().any(|v| b.ident.contains(v))));
}

#[test]
fn direct3d_9_before_469e_ignores_a_shader_gamma_value_it_has_no_use_for() {
    // An older build left a value the 469e names don't have; before 469e
    // the key does nothing, so the brightness still comes over.
    let lines = "UseFragmentProgram=True\r\nUseShaderGamma=True\r\nBrightness=10\r\n";
    let read = |profile| {
        super::source::read(
            &old_file(&ini(D3D9, 0.5, lines)),
            D3D9,
            profile,
            Platform::Windows,
        )
        .tone
    };
    let Unit::Read(t) = read(Profile::D3d9Pre469e) else {
        panic!("the brightness is read")
    };
    assert!((t.add - 10.0 / 255.0).abs() < 1e-12);
    // 469e reads the key, and that value isn't one of its names.
    assert_eq!(read(Profile::Rc7), Unit::Unreadable);
}

#[test]
fn numbers_the_game_s_types_can_t_hold_are_not_read() {
    // FLOAT: beyond a 32-bit float.
    assert_eq!(
        look(XOPENGL, 0.5, "MaxAnisotropy=1e100\r\n").filter,
        Unit::Unreadable
    );
    // Within it, but above what any card does: 16.
    let Unit::Read(f) = look(XOPENGL, 0.5, "MaxAnisotropy=1e30\r\n").filter else {
        panic!()
    };
    assert!((f.af - 16.0).abs() < 1e-12);
    assert_eq!(
        value(&write::filter(f), XOPENGL, "MaxAnisotropy"),
        Some("16.000000")
    );
    // INT: beyond a 32-bit integer.
    assert_eq!(
        look(D3D9, 0.5, "MaxAnisotropy=99999999999\r\n").filter,
        Unit::Unreadable
    );
    assert_eq!(
        look(D3D9, 0.5, "UseAA=True\r\nNumAASamples=4294967296\r\n").aa,
        Unit::Unreadable
    );
    assert_eq!(
        look(XOPENGL, 0.5, "GammaMultiplier=1e40\r\n").tone,
        Unit::Unreadable
    );
    // Every integer written fits its type.
    for out in every_out() {
        for s in &out.sets {
            if let Ok(n) = s.value.parse::<i64>() {
                assert!(i32::try_from(n).is_ok(), "{} {}", s.key, s.value);
            }
            if let Ok(x) = s.value.parse::<f64>() {
                assert!(x.abs() <= f64::from(f32::MAX), "{} {}", s.key, s.value);
            }
        }
    }
}

#[test]
fn drawing_below_the_screen_resolution_stays_icbind_s() {
    let out = write::aa(Aa::Below(0.5));
    assert_eq!(value(&out, ICBIND, "ResolutionScale"), Some("0.500000"));
    assert_eq!(value(&out, ICBIND, "NumAASamples"), Some("1"));
    assert_eq!(value(&out, D3D11, "AntialiasMode"), Some("Off"));
    let closed: Vec<Renderer> = out.close.iter().map(|(r, _)| *r).collect();
    assert_eq!(closed, [D3D11, VULKAN, OPENGL, XOPENGL, D3D9]);
    assert_eq!(
        out.line().unwrap(),
        "Direct3D 11, Vulkan, OpenGL, XOpenGL and Direct3D 9 can't draw below the screen resolution, so there the game is drawn at full resolution without anti-aliasing."
    );
}

#[test]
fn the_allowed_keys_and_the_never_list_are_disjoint_and_hold_every_write() {
    for (r, keys) in write::ALLOWED {
        for key in keys {
            assert!(!never(r.section(), key), "{} {key}", r.name());
            assert!(write::allowed(r.section(), key));
            assert!(!write::NEVER.contains(key), "{key}");
        }
    }
    for client in write::CLIENTS {
        assert!(write::allowed(client, "Brightness"));
        assert!(!write::allowed(client, "TextureDetail"));
    }
    assert!(!write::allowed(
        "D3D9Drv.D3D9RenderDevice",
        "UseShaderGamma"
    ));
    assert!(!write::allowed("D3D11Drv.D3D11RenderDevice", "UseVSync"));
    assert!(!write::allowed("Engine.Engine", "GameRenderDevice"));
    // Every renderer has its list.
    assert!(Renderer::ALL
        .iter()
        .all(|r| write::ALLOWED.iter().any(|(a, _)| a == r)));
    for out in every_out() {
        for s in &out.sets {
            assert!(
                write::allowed(s.section, s.key),
                "[{}] {}",
                s.section,
                s.key
            );
        }
    }
}

#[test]
fn linux_releases_are_in_the_table() {
    let b = build_of("VULKANDRV.SO", "cb1e95696102b1e7b2521cfddcca0d2f").unwrap();
    assert_eq!(b.ident, "UT v469e Linux amd64");
    assert_eq!(
        (b.platform, b.arch, b.size),
        (Platform::Linux, Arch::X64, 5_019_840)
    );
    assert_eq!(
        BUILDS
            .iter()
            .filter(|b| b.ident.ends_with("Linux amd64")
                || b.ident.ends_with("Linux x86")
                || b.ident.ends_with("Linux arm64"))
            .filter(|b| !b.ident.contains("RC"))
            .count(),
        18
    );
    assert_eq!(BUILDS.len(), 257);
}

#[test]
fn a_picture_entry_shows_the_old_value_only_for_the_old_renderer_s_own_setting() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    with_table(vec![fake(BIN32, "UT v469f - RC7", Profile::Rc7)], || {
        let old = old_with(dir.path(), "System", Some(BIN32), None);
        let folder = read_folder(&old, &install).unwrap();
        let p = super::prepare_known(&folder);
        let Some(Ok(l)) = &p.outcome else { panic!() };
        assert_eq!(
            super::own_value(&folder, l, D3D11.section(), "GammaOffset").as_deref(),
            Some("0.3")
        );
        assert_eq!(
            super::own_value(&folder, l, VULKAN.section(), "GammaOffset"),
            None
        );
        assert_eq!(
            super::own_value(&folder, l, "SDLDrv.SDLClient", "Brightness").as_deref(),
            Some("0.5")
        );
    });
}

// ---- which renderer file decides, and what the list shows -------------------

/// This install's `UnrealTournament.ini` holding `text`, in memory.
fn target_with(text: &str) -> crate::ut99::import::plan::Target {
    crate::ut99::import::plan::Target {
        game: std::path::PathBuf::new(),
        files: vec![crate::ut99::import::plan::TargetFile {
            file: SettingsFile::UnrealTournament,
            path: None,
            bytes: None,
            doc: IniDoc::parse(text.as_bytes()),
        }],
    }
}

/// The look's rows for the old folder `old` against this install's
/// `UnrealTournament.ini` `target`.
fn listed(old: &Path, install: &Path, target: &str) -> super::Listed {
    let folder = read_folder(old, install).unwrap();
    let p = super::prepare_known(&folder);
    super::list(
        &p,
        &folder,
        &target_with(target),
        &crate::ut99::check::Index::default(),
    )
}

fn entry<'a>(
    listed: &'a super::Listed,
    section: &str,
    key: &str,
) -> Option<&'a crate::ut99::import::plan::Entry> {
    listed
        .rows
        .iter()
        .flat_map(|r| &r.entries)
        .find(|e| e.section == section && e.key == key)
}

/// A made-up Linux build of Direct3D 11 for [`BIN64`].
fn linux_so() -> Build {
    Build {
        file: "D3D11DRV.SO",
        platform: Platform::Linux,
        ..fake(BIN64, "UT v469f - RC7 Linux amd64", Profile::Rc7)
    }
}

#[test]
fn an_unknown_file_beside_the_settings_is_not_passed_over_for_a_known_one() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    with_table(vec![linux_so()], || {
        // Beside the settings: a Windows file the table doesn't know and a
        // known Linux file. The settings may be the unknown build's.
        let old = old_with(dir.path(), "System", Some(b"an unknown D3D11Drv.dll"), None);
        fs::write(old.join("System/D3D11Drv.so"), BIN64).unwrap();
        assert_eq!(found_ident(&old, &install), Err(Skip::Ambiguous));
        // The same two files in a folder other than the settings' one: the
        // unknown one is passed over there.
        fs::rename(
            old.join("System/D3D11Drv.dll"),
            old.join("System64/D3D11Drv.dll"),
        )
        .unwrap();
        fs::rename(
            old.join("System/D3D11Drv.so"),
            old.join("System64/D3D11Drv.so"),
        )
        .unwrap();
        assert_eq!(
            found_ident(&old, &install),
            Ok("UT v469f - RC7 Linux amd64")
        );
    });
}

#[test]
fn an_unknown_file_beside_the_settings_skips_only_the_picture_settings() {
    use crate::ut99::import::plan::{build, Context, Target};
    use crate::ut99::import::policy::Group;
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    let game = install.join("game");
    fs::create_dir_all(game.join("System")).unwrap();
    fs::write(
        game.join("System/UnrealTournament.ini"),
        "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n",
    )
    .unwrap();
    let user = |sens: &str, fov: &str| {
        format!(
            "[Engine.PlayerPawn]\r\nMouseSensitivity={sens}\r\nDesiredFOV={fov}\r\nDefaultFOV={fov}\r\n"
        )
    };
    fs::write(game.join("System/User.ini"), user("1.000000", "90.000000")).unwrap();
    // PG's index knows every setting this install has.
    let mut index = crate::ut99::check::Index::default();
    for file in SettingsFile::ALL {
        let Ok(bytes) = fs::read(game.join("System").join(file.name())) else {
            continue;
        };
        let doc = IniDoc::parse(&bytes);
        let sections: Vec<String> = doc.section_names().map(str::to_string).collect();
        for section in sections {
            for (key, value) in doc.entries(&section) {
                index.known.push(crate::ut99::check::Known {
                    file,
                    section: section.clone(),
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    with_table(vec![linux_so()], || {
        let old = old_with(dir.path(), "System", Some(b"an unknown D3D11Drv.dll"), None);
        fs::write(old.join("System/D3D11Drv.so"), BIN64).unwrap();
        fs::write(old.join("System/User.ini"), user("3.200000", "100.000000")).unwrap();
        let folder = read_folder(&old, &install).unwrap();
        let target = Target::load(&game).unwrap();
        let plan = build(
            &folder,
            &target,
            &Context {
                index: &index,
                reserved: None,
            },
        );
        assert!(!plan
            .preview
            .groups
            .iter()
            .any(|g| g.group == Group::Picture));
        assert!(plan
            .preview
            .kept
            .iter()
            .any(|k| k == Skip::Ambiguous.sentence(crate::ut99::import::read::Source::Folder)));
        assert!(
            plan.preview.rows().any(|r| r.group != Group::Picture),
            "the other rows stay"
        );
    });
}

/// A made-up Direct3D 9 build for [`BIN32`].
fn d3d9_dll() -> Build {
    Build {
        renderer: D3D9,
        file: "D3D9DRV.DLL",
        ..fake(BIN32, "UT v469f - RC7", Profile::Rc7)
    }
}

/// An old folder `<dir>/Old` whose settings use Direct3D 9 at client
/// brightness 0.5 with `lines` in its section, [`BIN32`] beside them.
fn old_d3d9(dir: &Path, lines: &str) -> std::path::PathBuf {
    let old = dir.join("Old");
    fs::create_dir_all(old.join("System")).unwrap();
    fs::write(
        old.join("System/UnrealTournament.ini"),
        ini(D3D9, 0.5, lines),
    )
    .unwrap();
    fs::write(old.join("System/D3D9Drv.dll"), BIN32).unwrap();
    old
}

/// Direct3D 9's shader gamma (D3D9.cpp): `|x + a|^(1/k)`, the sum not
/// clamped at 0 (the pixel shader's `pow` takes the absolute value).
fn d3d9_shader(listed: &super::Listed, b: f64) -> [tone::Ramp; 3] {
    let f = |key: &str| -> f64 {
        entry(listed, D3D9.section(), key).map_or(0.0, |e| e.yours.parse().unwrap())
    };
    let a = f("Brightness") / 255.0;
    let o = f("GammaOffset");
    let chan = [
        f("GammaOffsetRed"),
        f("GammaOffsetGreen"),
        f("GammaOffsetBlue"),
    ];
    std::array::from_fn(|i| {
        let k = 2.5 * (b + o + chan[i]);
        std::array::from_fn(|n| (n as f64 / 255.0 + a).abs().powf(1.0 / k).clamp(0.0, 1.0))
    })
}

#[test]
fn direct3d_9_here_is_fitted_for_the_way_it_draws_its_gamma() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    with_table(vec![d3d9_dll()], || {
        // The old Direct3D 9 drew on the ramp with Brightness=-10: shades
        // below 10/255 are black.
        let old = old_d3d9(dir.path(), "Brightness=-10\r\n");
        let source: [tone::Ramp; 3] = std::array::from_fn(|_| {
            std::array::from_fn(|n| (n as f64 / 255.0 - 10.0 / 255.0).max(0.0).powf(1.0 / 1.25))
        });
        let line = |l: &super::Listed| {
            l.rows
                .iter()
                .find(|r| r.id == super::TONE)
                .and_then(|r| r.lines.first().cloned())
                .unwrap_or_default()
        };
        let brightness =
            |l: &super::Listed| entry(l, D3D9.section(), "Brightness").map(|e| e.yours.clone());

        // On the ramp here: the lift goes over as it is, exactly.
        let ramp = listed(&old, &install, "");
        assert_eq!(brightness(&ramp).as_deref(), Some("-10"));
        assert!(!line(&ramp).contains("Direct3D 9"), "{}", line(&ramp));
        // The same keys drawn by the shader would fold the dark shades up.
        let (folded, _) = diff(&d3d9_shader(&ramp, 0.5), &source);
        assert!(folded > 15.0, "{folded}");

        // Shader gamma possible here (Always, or Non-fullscreen, which
        // follows the window state while the game runs): no negative lift,
        // the closest curve, and the line says why.
        for mode in ["Always", "Non-fullscreen", "2"] {
            let here = format!(
                "[D3D9Drv.D3D9RenderDevice]\r\nUseFragmentProgram=True\r\nUseShaderGamma={mode}\r\n"
            );
            let shader = listed(&old, &install, &here);
            assert_eq!(brightness(&shader).as_deref(), Some("0"), "{mode}");
            assert!(
                line(&shader).contains(
                    "Direct3D 9 in this install can draw brightness with a shader, which can't make the darkest shades darker, so the closest it has is used."
                ),
                "{}",
                line(&shader)
            );
            let (max, _) = diff(&d3d9_shader(&shader, 0.5), &source);
            assert!(max < folded && max < 12.0, "{mode}: {max}");
            // The player's Direct3D 9 gamma choice is only read, never written
            // (OpenGL's own UseShaderGamma is one of its tone keys).
            for l in [&ramp, &shader] {
                assert!(l
                    .rows
                    .iter()
                    .flat_map(|r| &r.entries)
                    .all(|e| e.section != D3D9.section()
                        || (e.key != "UseShaderGamma" && e.key != "UseFragmentProgram")));
            }
        }

        // Fragment programs off, or shader gamma Never: the ramp.
        for here in [
            "[D3D9Drv.D3D9RenderDevice]\r\nUseFragmentProgram=False\r\nUseShaderGamma=Always\r\n",
            "[D3D9Drv.D3D9RenderDevice]\r\nUseFragmentProgram=True\r\nUseShaderGamma=Never\r\n",
        ] {
            let l = listed(&old, &install, here);
            assert_eq!(brightness(&l).as_deref(), Some("-10"), "{here}");
        }

        // A lift of 0 or more draws the same on both: the same rows.
        let old = old_d3d9(dir.path(), "Brightness=10\r\n");
        let shader =
            "[D3D9Drv.D3D9RenderDevice]\r\nUseFragmentProgram=True\r\nUseShaderGamma=Always\r\n";
        let a = listed(&old, &install, "");
        let b = listed(&old, &install, shader);
        let rows = |l: &super::Listed| {
            l.rows
                .iter()
                .map(|r| (r.entries.clone(), r.lines.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&a), rows(&b));
    });
}

#[test]
fn a_colour_saturation_the_other_renderers_lack_is_named_once() {
    for source in [D3D11, VULKAN] {
        // A neutral grey curve: every renderer draws the grey exactly.
        let t = tone_of(source, 0.5, "Saturation=128\r\n");
        let out = write::tone(&t, D3d9Gamma::Ramp);
        assert_eq!(
            out.line().as_deref(),
            Some("ICBIND, OpenGL, XOpenGL and Direct3D 9 have no colour saturation setting, so colours are drawn at full strength there.")
        );
        // Full colour is what every renderer draws: no line.
        for lines in [
            "Saturation=255\r\n",
            "",
            "Saturation=255\r\nGrayFormula=2\r\n",
        ] {
            let t = tone_of(source, 0.5, lines);
            assert_eq!(write::tone(&t, D3d9Gamma::Ramp).line(), None, "{lines}");
        }
    }
}

#[test]
fn the_brightness_shown_is_the_one_converted() {
    let dir = tempfile::tempdir().unwrap();
    let install = install_in(dir.path());
    // A Linux renderer and no ViewportManager: the game reads the SDL
    // client, 0.4, not the Windows client's 0.5.
    let old = dir.path().join("Old");
    fs::create_dir_all(old.join("System")).unwrap();
    fs::write(
        old.join("System/UnrealTournament.ini"),
        "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n\
         [WinDrv.WindowsClient]\r\nBrightness=0.5\r\n\r\n\
         [SDLDrv.SDLClient]\r\nBrightness=0.4\r\n\r\n\
         [D3D11Drv.D3D11RenderDevice]\r\nGammaOffset=0.1\r\n",
    )
    .unwrap();
    fs::write(old.join("System/D3D11Drv.so"), BIN64).unwrap();
    with_table(vec![linux_so()], || {
        let l = listed(&old, &install, "");
        for client in write::CLIENTS {
            let e = entry(&l, client, "Brightness").unwrap();
            assert_eq!(e.old.as_deref(), Some("0.4"), "{client}");
            assert_eq!(e.yours, "0.400000", "{client}");
        }
    });
}
