use resvg::tiny_skia;
use resvg::usvg;

pub(super) struct RgbaImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[cfg(not(target_os = "macos"))]
const GLYPH_SVG: &[u8] = include_bytes!("../../../assets/app-icon.svg");

#[cfg(not(target_os = "macos"))]
const SIZE: u32 = 32;

#[cfg(not(target_os = "macos"))]
const AMBER: (u8, u8, u8) = (0xF5, 0x9E, 0x0B);

#[cfg(target_os = "macos")]
pub(super) fn render(groups: &[super::quota::QuotaBars]) -> Option<RgbaImage> {
    use crate::core::agent_quota::{Provider, Remaining};
    use std::fmt::Write;

    // tray-icon sizes images to 18 points tall. Draw in points, then rasterize at 2×.
    let mut shapes = format!(
        r#"<g transform="translate(0 -2) scale({})">{}</g>"#,
        22.0 / 96.0,
        include_str!("../../../assets/tray.svg")
    );
    let mut x = 22;
    for group in groups {
        let mark = match group.provider {
            Provider::Codex => include_str!("../../../assets/icons/agents/codex.svg"),
            Provider::Droid => include_str!("../../../assets/icons/agents/droid.svg"),
        };
        x += 4;
        write!(
            shapes,
            r#"<g transform="translate({x} 3) scale(.5)">{mark}</g>"#
        )
        .ok()?;
        x += 12 + 2;
        if group.values.is_empty() {
            write!(
                shapes,
                r#"<rect x="{x}" y="8" width="5" height="2" rx="1" opacity=".55"/>"#
            )
            .ok()?;
            x += 5;
            continue;
        }
        for (i, value) in group.values.iter().enumerate() {
            if i > 0 {
                x += 2;
            }
            match value {
                Remaining::Percent(percent) => {
                    let height = 12.0 * f32::from(*percent) / 100.0;
                    let top = 15.0 - height;
                    write!(shapes, r##"<g transform="translate({x} 0)" clip-path="url(#bar)"><rect y="3" width="3" height="12" opacity=".28"/><rect y="{top}" width="3" height="{height}"/></g>"##).ok()?;
                    x += 3;
                }
                Remaining::Unlimited => {
                    write!(shapes, r#"<path transform="translate({x} 9)" d="M4 0 C2 -3.5 .6 -2.5 .6 0 S2 3.5 4 0 S7.4 -2.5 7.4 0 S6 3.5 4 0" fill="none" stroke="black" stroke-width="1.15"/>"#).ok()?;
                    x += 8;
                }
            }
        }
    }
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{x}" height="18"><defs><clipPath id="bar"><rect y="3" width="3" height="12" rx="1.5"/></clipPath></defs>{shapes}</svg>"#
    );
    let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(x * 2, 36)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(2., 2.),
        &mut pixmap.as_mut(),
    );
    Some(to_rgba(&pixmap))
}

#[cfg(not(target_os = "macos"))]
pub(super) fn render(attention: bool) -> Option<RgbaImage> {
    let tree = usvg::Tree::from_data(GLYPH_SVG, &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(SIZE, SIZE)?;
    resvg::render(&tree, fit_center(&tree, SIZE), &mut pixmap.as_mut());

    if attention {
        badge(&mut pixmap);
    }

    Some(to_rgba(&pixmap))
}

pub(super) fn agent_avatar(
    agent: crate::core::cli_agent::CLIAgent,
    status: crate::core::cli_agent::AgentStatus,
) -> Option<tiny_skia::Pixmap> {
    use gpui::AssetSource as _;

    const SIZE: u32 = 32;
    let s = SIZE as f32;
    let mut pixmap = tiny_skia::Pixmap::new(SIZE, SIZE)?;

    let accent = agent.accent_rgb();
    let mut paint = tiny_skia::Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(
        (accent >> 16) as u8,
        (accent >> 8) as u8,
        accent as u8,
        0xFF,
    );
    let mut pb = tiny_skia::PathBuilder::new();
    pb.push_circle(s / 2.0, s / 2.0, s / 2.0);
    let disc = pb.finish()?;
    pixmap.fill_path(
        &disc,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );

    let svg = crate::ui::assets::Assets
        .load(agent.icon_path())
        .ok()
        .flatten()?;
    let tree = usvg::Tree::from_data(&svg, &usvg::Options::default()).ok()?;
    let glyph_size = (s * 0.60).round() as u32;
    let mut glyph = tiny_skia::Pixmap::new(glyph_size, glyph_size)?;
    resvg::render(&tree, fit_center(&tree, glyph_size), &mut glyph.as_mut());
    // Not a hard-coded white: a mark whose brand colour *is* the mark —
    // TraeCode's green on a black disc — comes out here as a white silhouette
    // while the tab avatar draws it green, which is the same agent wearing two
    // faces. `icon_rgb` is the one answer both draw sites read.
    let mark = agent.icon_rgb();
    recolor(
        &mut glyph,
        ((mark >> 16) as u8, (mark >> 8) as u8, mark as u8),
    );
    let offset = ((SIZE - glyph_size) / 2) as i32;
    pixmap.draw_pixmap(
        offset,
        offset,
        glyph.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        tiny_skia::Transform::identity(),
        None,
    );

    if let Some(rgb) = status.dot_rgb() {
        let (cx, cy, r) = (s * 0.80, s * 0.80, s * 0.17);
        let circle = |radius: f32| {
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(cx, cy, radius);
            pb.finish()
        };
        if let Some(ring) = circle(r * 1.45) {
            paint.blend_mode = tiny_skia::BlendMode::Clear;
            pixmap.fill_path(
                &ring,
                &paint,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
        }
        if let Some(dot) = circle(r) {
            paint.blend_mode = tiny_skia::BlendMode::SourceOver;
            paint.set_color_rgba8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 0xFF);
            pixmap.fill_path(
                &dot,
                &paint,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }

    Some(pixmap)
}

fn fit_center(tree: &usvg::Tree, size: u32) -> tiny_skia::Transform {
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = size as f32 / w.max(h);
    tiny_skia::Transform::from_scale(scale, scale).post_translate(
        (size as f32 - w * scale) / 2.0,
        (size as f32 - h * scale) / 2.0,
    )
}

pub(super) fn to_rgba(pixmap: &tiny_skia::Pixmap) -> RgbaImage {
    let mut data = Vec::with_capacity(pixmap.data().len());
    for p in pixmap.pixels() {
        let c = p.demultiply();
        data.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    RgbaImage {
        data,
        width: pixmap.width(),
        height: pixmap.height(),
    }
}

fn recolor(pixmap: &mut tiny_skia::Pixmap, rgb: (u8, u8, u8)) {
    for p in pixmap.pixels_mut() {
        let a = p.alpha();
        let mul = |c: u8| ((c as u16 * a as u16) / 255) as u8;
        if let Some(np) =
            tiny_skia::PremultipliedColorU8::from_rgba(mul(rgb.0), mul(rgb.1), mul(rgb.2), a)
        {
            *p = np;
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn badge(pixmap: &mut tiny_skia::Pixmap) {
    let s = SIZE as f32;
    let (cx, cy) = (s * 0.78, s * 0.22);
    let r = s * 0.20;
    let circle = |radius: f32| {
        let mut pb = tiny_skia::PathBuilder::new();
        pb.push_circle(cx, cy, radius);
        pb.finish()
    };
    let mut paint = tiny_skia::Paint {
        anti_alias: true,
        ..Default::default()
    };

    if let Some(ring) = circle(r * 1.35) {
        paint.blend_mode = tiny_skia::BlendMode::Clear;
        pixmap.fill_path(
            &ring,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }
    if let Some(dot) = circle(r) {
        paint.blend_mode = tiny_skia::BlendMode::SourceOver;
        paint.set_color_rgba8(AMBER.0, AMBER.1, AMBER.2, 0xFF);
        pixmap.fill_path(
            &dot,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

#[cfg(target_os = "linux")]
pub(super) fn render_argb(attention: bool) -> Option<(Vec<u8>, u32)> {
    let img = render(attention)?;
    let mut argb = Vec::with_capacity(img.data.len());
    for px in img.data.chunks_exact(4) {
        argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    Some((argb, img.width))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::cli_agent::{AgentStatus, CLIAgent};

    #[test]
    fn recolor_keeps_alpha_and_flattens_color() {
        let mut pm = tiny_skia::Pixmap::new(2, 2).unwrap();
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(10, 200, 30, 128);
        pm.fill_rect(
            tiny_skia::Rect::from_xywh(0.0, 0.0, 2.0, 2.0).unwrap(),
            &paint,
            tiny_skia::Transform::identity(),
            None,
        );
        let alphas: Vec<u8> = pm.pixels().iter().map(|p| p.alpha()).collect();
        recolor(&mut pm, (0xFF, 0xFF, 0xFF));
        for (p, a) in pm.pixels().iter().zip(alphas) {
            assert_eq!(p.alpha(), a);
            assert!(p.red().abs_diff(a) <= 1, "red {} vs alpha {a}", p.red());
            assert_eq!(p.red(), p.green());
            assert_eq!(p.green(), p.blue());
        }
    }

    #[test]
    fn to_rgba_demultiplies() {
        let mut pm = tiny_skia::Pixmap::new(1, 1).unwrap();
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(255, 0, 0, 128);
        pm.fill_rect(
            tiny_skia::Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap(),
            &paint,
            tiny_skia::Transform::identity(),
            None,
        );
        let img = to_rgba(&pm);
        assert_eq!((img.width, img.height), (1, 1));
        let px = &img.data[0..4];
        assert_eq!(px[3], 128);
        assert!(px[0] >= 253, "red demultiplied back to ~255, got {}", px[0]);
        assert_eq!((px[1], px[2]), (0, 0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn render_produces_template_glyph() {
        let img = render(&[]).unwrap();
        assert_eq!((img.width, img.height), (44, 36));
        assert_eq!(img.data.len(), (44 * 36 * 4) as usize);
        let covered = img.data.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(covered > 0, "icon rendered fully transparent");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn compact_quota_bars_fill_from_the_bottom() {
        use crate::core::agent_quota::{Provider, Remaining::Percent};
        use crate::ui::tray::quota::QuotaBars;

        let img = render(&[
            QuotaBars {
                provider: Provider::Codex,
                values: vec![Percent(93)],
            },
            QuotaBars {
                provider: Provider::Droid,
                values: vec![Percent(88), Percent(27), Percent(80)],
            },
        ])
        .unwrap();
        assert_eq!((img.width / 2, img.height / 2), (74, 18));
        let alpha = |x: usize, y: usize| img.data[(y * img.width as usize + x) * 4 + 3];
        // The middle Droid track has 27% left. Both neighbours remain mostly full.
        assert!(alpha(125, 18) > 240);
        assert!((50..100).contains(&alpha(135, 18)));
        assert!(alpha(135, 27) > 240);
        assert!(alpha(145, 18) > 240);
        assert!(alpha(140, 18) == 0);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn render_produces_both_states() {
        let normal = render(false).unwrap();
        let attention = render(true).unwrap();
        for img in [&normal, &attention] {
            assert_eq!((img.width, img.height), (SIZE, SIZE));
            assert_eq!(img.data.len(), (SIZE * SIZE * 4) as usize);
            let covered = img.data.chunks_exact(4).filter(|p| p[3] > 0).count();
            assert!(covered > 0, "icon rendered fully transparent");
        }
        assert_ne!(normal.data, attention.data);
    }

    #[test]
    fn agent_avatar_renders_brand_and_fallback() {
        for agent in CLIAgent::ALL {
            let idle = agent_avatar(agent, AgentStatus::Idle).unwrap();
            let waiting = agent_avatar(agent, AgentStatus::Waiting).unwrap();
            assert_eq!((idle.width(), idle.height()), (32, 32));
            assert_eq!(idle.pixel(0, 0).unwrap().alpha(), 0);
            assert!(idle.pixel(16, 16).unwrap().alpha() > 0);
            let shades: std::collections::HashSet<_> = idle
                .pixels()
                .iter()
                .filter(|p| p.alpha() == 0xFF)
                .map(|p| (p.red(), p.green(), p.blue()))
                .collect();
            assert!(
                shades.len() > 1,
                "{} rendered as a bare disc — its glyph drew nothing",
                agent.display_name()
            );
            assert_ne!(idle.data(), waiting.data());
        }
    }

    /// The tab avatar and the tray icon draw the same mark, so they have to
    /// draw it in the same colour.
    ///
    /// The tray used to recolour every glyph white regardless. That is
    /// invisible for the nineteen agents whose mark *is* a white silhouette on
    /// a brand-coloured disc, and wrong for the one whose mark carries the
    /// colour itself: TraeCode came out white here while the tab strip drew it
    /// green. Reading `icon_rgb` at both sites is what keeps one agent from
    /// having two faces, and this asserts the tray actually reads it.
    #[test]
    fn the_tray_draws_each_mark_in_the_agents_own_colour() {
        for agent in CLIAgent::ALL {
            let avatar = agent_avatar(agent, AgentStatus::Idle).unwrap();
            let mark = agent.icon_rgb();
            let want = ((mark >> 16) as u8, (mark >> 8) as u8, mark as u8);
            // Fully opaque only: the anti-aliased rim of the glyph is a blend
            // of the mark and the disc under it and is nobody's brand colour.
            let solid: std::collections::HashSet<_> = avatar
                .pixels()
                .iter()
                .filter(|p| p.alpha() == 0xFF)
                .map(|p| (p.red(), p.green(), p.blue()))
                .collect();
            assert!(
                solid.contains(&want),
                "{} should draw its mark in {want:?}; the solid colours on its \
                 avatar are {solid:?}",
                agent.display_name()
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn render_argb_reorders_bytes() {
        let rgba = render(false).unwrap();
        let (argb, size) = render_argb(false).unwrap();
        assert_eq!(size, rgba.width);
        assert_eq!(argb.len(), rgba.data.len());
        for (a4, r4) in argb.chunks_exact(4).zip(rgba.data.chunks_exact(4)) {
            assert_eq!(a4, [r4[3], r4[0], r4[1], r4[2]]);
        }
    }
}
