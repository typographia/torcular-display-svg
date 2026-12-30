//! SVG export for the device-neutral display IR.
//!
//! The exporter consumes DisplayList only: no document, no font search.  It is
//! the visual debugging view for the IR and the interchange path for a page
//! that a backend cannot rasterise.  Every approximation is reported in
//! Svg::warnings instead of being silently dropped.

use rustc_hash::FxHashMap;
use std::fmt::Write as _;

use base64::Engine as _;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use torcular_display::{
    BlendMode, DisplayList, DrawOp, ImageColorSpace, ImageData, ImageFilter, PathSegment,
    ShadingKind, StrokeCap, StrokeJoin, StrokeStyle,
};

pub struct Svg {
    pub svg: String,
    pub warnings: Vec<String>,
}

struct Ctx {
    width: f32,
    height: f32,
    matrix: [f32; 6],
    defs: String,
    body: String,
    warnings: Vec<String>,
    next_id: usize,
    glyphs: FxHashMap<(usize, usize, u32), Option<String>>,
}

fn css_blend(blend: BlendMode) -> Option<&'static str> {
    Some(match blend {
        BlendMode::Normal => return None,
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Overlay => "overlay",
        BlendMode::Darken => "darken",
        BlendMode::Lighten => "lighten",
        BlendMode::ColorDodge => "color-dodge",
        BlendMode::ColorBurn => "color-burn",
        BlendMode::HardLight => "hard-light",
        BlendMode::SoftLight => "soft-light",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
        BlendMode::Hue => "hue",
        BlendMode::Saturation => "saturation",
        BlendMode::Color => "color",
        BlendMode::Luminosity => "luminosity",
    })
}

fn css_cap(cap: StrokeCap) -> &'static str {
    match cap {
        StrokeCap::Butt => "butt",
        StrokeCap::Round => "round",
        StrokeCap::Square => "square",
    }
}

fn css_join(join: StrokeJoin) -> &'static str {
    match join {
        StrokeJoin::Miter => "miter",
        StrokeJoin::Round => "round",
        StrokeJoin::Bevel => "bevel",
    }
}

fn hex(colour: [f32; 4]) -> String {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(colour[0]),
        channel(colour[1]),
        channel(colour[2])
    )
}

fn paint(fill: Option<[f32; 4]>, stroke: Option<[f32; 4]>, width: f32) -> String {
    let mut out = String::new();
    match fill {
        Some(colour) => {
            let _ = write!(out, " fill=\"{}\"", hex(colour));
            if colour[3] < 1.0 {
                let _ = write!(out, " fill-opacity=\"{:.3}\"", colour[3]);
            }
        }
        None => out.push_str(" fill=\"none\""),
    }
    if let Some(colour) = stroke {
        let _ = write!(
            out,
            " stroke=\"{}\" stroke-width=\"{width:.3}\"",
            hex(colour)
        );
        if colour[3] < 1.0 {
            let _ = write!(out, " stroke-opacity=\"{:.3}\"", colour[3]);
        }
    }
    out
}

fn matrix_rotated_or_skewed(matrix: [f32; 6]) -> bool {
    matrix[1].abs() > 0.01 || matrix[2].abs() > 0.01
}

impl Ctx {
    fn new(width: f32, height: f32, matrix: [f32; 6]) -> Self {
        Self {
            width,
            height,
            matrix,
            defs: String::new(),
            body: String::new(),
            warnings: Vec::new(),
            next_id: 0,
            glyphs: FxHashMap::default(),
        }
    }

    #[cold]
    fn warn_missing_glyph(&mut self, gid: u32) {
        let message = format!("glyph {gid} has no outline");
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }

    fn warn(&mut self, message: String) {
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }

    fn id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{}", self.next_id)
    }

    /// Page points to SVG user units (the viewport matrix already flips y and
    /// applies the crop offset and rotation).
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        let m = &self.matrix;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }

    fn path_data(&self, segments: &[PathSegment]) -> String {
        let mut out = String::new();
        let mut first = true;
        for segment in segments {
            match segment {
                PathSegment::MoveTo(point) => {
                    let (x, y) = self.point(point.x as f32 / 1.0e6, point.y as f32 / 1.0e6);
                    let _ = write!(out, "{}{x:.3} {y:.3}", if first { "M" } else { " M" });
                    first = false;
                }
                PathSegment::LineTo(point) => {
                    let (x, y) = self.point(point.x as f32 / 1.0e6, point.y as f32 / 1.0e6);
                    let _ = write!(out, " L{x:.3} {y:.3}");
                }
                PathSegment::CubicTo {
                    control1,
                    control2,
                    to,
                } => {
                    let (x1, y1) = self.point(control1.x as f32 / 1.0e6, control1.y as f32 / 1.0e6);
                    let (x2, y2) = self.point(control2.x as f32 / 1.0e6, control2.y as f32 / 1.0e6);
                    let (x, y) = self.point(to.x as f32 / 1.0e6, to.y as f32 / 1.0e6);
                    let _ = write!(out, " C{x1:.3} {y1:.3} {x2:.3} {y2:.3} {x:.3} {y:.3}");
                }
                PathSegment::Close => out.push_str(" Z"),
            }
        }
        out
    }

    fn clip_path_data(&self, segments: &torcular_display::ClipPath) -> String {
        let mut out = String::new();
        let mut first = true;
        for segment in segments.iter() {
            match segment {
                torcular_display::PathSegment::MoveTo(point) => {
                    let (x, y) = self.point(point.x, point.y);
                    let _ = write!(out, "{}{x:.3} {y:.3}", if first { "M" } else { " M" });
                    first = false;
                }
                torcular_display::PathSegment::LineTo(point) => {
                    let (x, y) = self.point(point.x, point.y);
                    let _ = write!(out, " L{x:.3} {y:.3}");
                }
                torcular_display::PathSegment::CubicTo {
                    control1,
                    control2,
                    to,
                } => {
                    let (x1, y1) = self.point(control1.x, control1.y);
                    let (x2, y2) = self.point(control2.x, control2.y);
                    let (x, y) = self.point(to.x, to.y);
                    let _ = write!(out, " C{x1:.3} {y1:.3} {x2:.3} {y2:.3} {x:.3} {y:.3}");
                }
                torcular_display::PathSegment::Close => out.push_str(" Z"),
            }
        }
        out
    }

    fn glyph_path_data(
        &self,
        outline: &torcular_display::GlyphOutline,
        origin: torcular_layout::Point,
    ) -> String {
        let ox = origin.x as f64 / 1.0e6;
        let oy = origin.y as f64 / 1.0e6;
        let mut out = String::new();
        let mut first = true;
        for segment in &outline.segments {
            match segment {
                torcular_display::PathSegment::MoveTo(point) => {
                    let (x, y) = self.point(point.x + ox as f32, point.y + oy as f32);
                    let _ = write!(out, "{}{x:.3} {y:.3}", if first { "M" } else { " M" });
                    first = false;
                }
                torcular_display::PathSegment::LineTo(point) => {
                    let (x, y) = self.point(point.x + ox as f32, point.y + oy as f32);
                    let _ = write!(out, " L{x:.3} {y:.3}");
                }
                torcular_display::PathSegment::CubicTo {
                    control1,
                    control2,
                    to,
                } => {
                    let (x1, y1) = self.point(control1.x + ox as f32, control1.y + oy as f32);
                    let (x2, y2) = self.point(control2.x + ox as f32, control2.y + oy as f32);
                    let (x, y) = self.point(to.x + ox as f32, to.y + oy as f32);
                    let _ = write!(out, " C{x1:.3} {y1:.3} {x2:.3} {y2:.3} {x:.3} {y:.3}");
                }
                torcular_display::PathSegment::Close => out.push_str(" Z"),
            }
        }
        out
    }

    fn stroke_attrs(&self, style: Option<&StrokeStyle>) -> String {
        let Some(style) = style else {
            return String::new();
        };
        let mut out = format!(
            " stroke-linecap=\"{}\" stroke-linejoin=\"{}\" stroke-miterlimit=\"{:.2}\"",
            css_cap(style.cap),
            css_join(style.join),
            style.miter_limit
        );
        if !style.dash.is_empty() {
            let dashes = style
                .dash
                .iter()
                .map(|value| format!("{value:.3}"))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = write!(out, " stroke-dasharray=\"{dashes}\"");
            if style.dash_offset != 0.0 {
                let _ = write!(out, " stroke-dashoffset=\"{:.3}\"", style.dash_offset);
            }
        }
        out
    }

    /// Outline in em units, cached per (face, gid).  Placement is applied as
    /// an SVG transform at emit time, so repeated glyphs reuse one path.
    fn glyph_outline(&mut self, face: &[u8], face_index: u32, gid: u32) -> Option<String> {
        let key = (face.as_ptr() as usize, face.len(), gid);
        if let Some(cached) = self.glyphs.get(&key) {
            return cached.clone();
        }
        let mut pen = SvgPen {
            out: String::new(),
            started: false,
        };
        let mut path = FontRef::from_index(face, face_index).ok().and_then(|font| {
            let glyph = font.outline_glyphs().get(GlyphId::new(gid))?;
            let settings = DrawSettings::unhinted(Size::new(1.0), LocationRef::default());
            glyph.draw(settings, &mut pen).ok()?;
            Some(pen.out)
        });
        // A bare Type 1 (/FontFile) or bare CFF program is not an sfnt, so
        // skrifa cannot open it; FreeType can, and the translated page keeps
        // such a source face for verbatim runs.  Draw it through the same
        // unhinted outline path pdfium uses for Type 1 text.
        #[cfg(not(target_arch = "wasm32"))]
        if path.is_none() {
            path = torcular_freetype::glyph_outline_events(face, gid, 1.0, false)
                .filter(|events| !events.is_empty())
                .map(|events| outline_events_path(&events));
        }
        self.glyphs.insert(key, path.clone());
        path
    }

    fn blend_attr(blend: BlendMode) -> String {
        match css_blend(blend) {
            Some(name) => format!(" style=\"mix-blend-mode:{name}\""),
            None => String::new(),
        }
    }

    fn image(&mut self, image: &ImageData, matrix: [f32; 6], alpha: f32, blend: BlendMode) {
        if image.image_mask {
            self.warn("image masks are not exported".to_string());
            return;
        }
        let (a, b, c, d, e, f) = (
            matrix[0], matrix[1], matrix[2], matrix[3], matrix[4], matrix[5],
        );
        let corner = |u: f32, v: f32| {
            let x = a * u + c * v + e;
            let y = b * u + d * v + f;
            self.point(x, y)
        };
        let p0 = corner(0.0, 0.0);
        let p1 = corner(1.0, 0.0);
        let p2 = corner(0.0, 1.0);
        let Some((mime, bytes)) = encode_image(image) else {
            self.warn(format!("image filter {:?} is not exported", image.filter));
            return;
        };
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let m = self.matrix;
        let sa = m[0] * a + m[2] * b;
        let sb = m[1] * a + m[3] * b;
        let sc = m[0] * c + m[2] * d;
        let sd = m[1] * c + m[3] * d;
        let se = m[0] * e + m[2] * f + m[4];
        let sf = m[1] * e + m[3] * f + m[5];
        // Image space is y-down and page space is y-up, so a negative d is
        // the normal flip; b/c (or rotation/skew in the page matrix) mean
        // rotation or skew, which SVG's transform matrix expresses exactly.
        if matrix_rotated_or_skewed([a, b, c, d, e, f]) || sb.abs() > 0.01 || sc.abs() > 0.01 {
            let _ = writeln!(
                self.body,
                "<image x=\"0\" y=\"0\" width=\"1\" height=\"1\" preserveAspectRatio=\"none\" opacity=\"{alpha:.3}\"{} transform=\"matrix({sa:.4} {sb:.4} {sc:.4} {sd:.4} {se:.4} {sf:.4})\" xlink:href=\"data:{mime};base64,{data}\" href=\"data:{mime};base64,{data}\"/>",
                Self::blend_attr(blend)
            );
            return;
        }
        let (x, y) = (p0.0.min(p1.0).min(p2.0), p0.1.min(p1.1).min(p2.1));
        let width = (p1.0 - p0.0).abs().max(0.01);
        let height = (p2.1 - p0.1).abs().max(0.01);
        let _ = writeln!(
            self.body,
            "<image x=\"{x:.3}\" y=\"{y:.3}\" width=\"{width:.3}\" height=\"{height:.3}\" preserveAspectRatio=\"none\" opacity=\"{alpha:.3}\"{} xlink:href=\"data:{mime};base64,{data}\" href=\"data:{mime};base64,{data}\"/>",
            Self::blend_attr(blend)
        );
    }

    fn emit(&mut self, ops: &[DrawOp]) {
        for op in ops {
            match op {
                DrawOp::GlyphPath {
                    outline,
                    fill,
                    blend,
                    glyph,
                    ..
                } => {
                    let data = self.glyph_path_data(outline, glyph.origin);
                    if data.is_empty() {
                        continue;
                    }
                    let _ = write!(
                        self.body,
                        "<path d=\"{data}\"{} fill-rule=\"nonzero\"{} />\n",
                        paint(*fill, None, 0.0),
                        Self::blend_attr(*blend)
                    );
                }
                DrawOp::Path {
                    segments,
                    fill,
                    stroke,
                    width,
                    stroke_style,
                    even_odd,
                    blend,
                    ..
                } => {
                    let data = self.path_data(segments);
                    if data.is_empty() {
                        continue;
                    }
                    let _ = write!(
                        self.body,
                        "<path d=\"{data}\"{}{} fill-rule=\"{}\"{} />\n",
                        paint(*fill, stroke.as_deref().copied(), *width),
                        self.stroke_attrs(stroke_style.as_deref()),
                        if *even_odd { "evenodd" } else { "nonzero" },
                        Self::blend_attr(*blend)
                    );
                }
                DrawOp::Glyph {
                    face,
                    face_index,
                    gid,
                    linear,
                    origin,
                    fill,
                    blend,
                    ..
                } => {
                    let Some(path) = self.glyph_outline(face.as_slice(), *face_index, *gid) else {
                        self.warn_missing_glyph(*gid);
                        continue;
                    };
                    let ox = origin.x as f32 / 1.0e6;
                    let oy = origin.y as f32 / 1.0e6;
                    let m = &self.matrix;
                    let (l0, l1, l2, l3) = (linear[0], linear[1], linear[2], linear[3]);
                    let (sx, kx, ky, sy, tx, ty) = (m[0], m[2], m[1], m[3], m[4], m[5]);
                    // linear is [sx, kx, ky, sy]: x' = l0*x + l1*y,
                    // y' = l2*x + l3*y (tiny-skia Transform::from_row).
                    let matrix = [
                        sx * l0 + kx * l2,
                        ky * l0 + sy * l2,
                        sx * l1 + kx * l3,
                        ky * l1 + sy * l3,
                        sx * ox + kx * oy + tx,
                        ky * ox + sy * oy + ty,
                    ];
                    let _ = write!(
                        self.body,
                        "<path d=\"{path}\" transform=\"matrix({:.6} {:.6} {:.6} {:.6} {:.3} {:.3})\"{}{} />\n",
                        matrix[0],
                        matrix[1],
                        matrix[2],
                        matrix[3],
                        matrix[4],
                        matrix[5],
                        paint(Some(*fill), None, 0.0),
                        Self::blend_attr(*blend)
                    );
                }
                DrawOp::GlyphRun { .. } => {
                    self.warn("GlyphRun ops are not exported (no producer today)".to_string());
                }
                DrawOp::Image {
                    image,
                    matrix,
                    alpha,
                    blend,
                    ..
                } => {
                    self.image(image, *matrix, *alpha, *blend);
                }
                DrawOp::TilingPattern { pattern, .. } => {
                    if matrix_rotated_or_skewed(pattern.matrix) {
                        self.warn(
                            "rotated or skewed tiling patterns are not exported yet".to_string(),
                        );
                    } else {
                        self.warn("tiling patterns are not exported yet".to_string());
                    }
                }
                DrawOp::Shading {
                    bbox,
                    shading,
                    alpha,
                    blend,
                    ..
                } => {
                    if matrix_rotated_or_skewed(shading.matrix) {
                        self.warn(
                            "rotated or skewed shading transforms are approximated by an untransformed gradient"
                                .to_string(),
                        );
                    }
                    let id = self.id("grad");
                    let (tag, attrs) = match &shading.kind {
                        ShadingKind::Axial { start, end } => {
                            let (x1, y1) = self.point(start[0], start[1]);
                            let (x2, y2) = self.point(end[0], end[1]);
                            let mut attrs = String::new();
                            let _ = write!(
                                attrs,
                                "x1=\"{x1:.3}\" y1=\"{y1:.3}\" x2=\"{x2:.3}\" y2=\"{y2:.3}\" spreadMethod=\"pad\""
                            );
                            ("linearGradient", attrs)
                        }
                        ShadingKind::Radial {
                            start,
                            start_radius,
                            end,
                            end_radius,
                        } => {
                            let (cx, cy) = self.point(end[0], end[1]);
                            let (fx, fy) = self.point(start[0], start[1]);
                            let mut attrs = String::new();
                            let _ = write!(
                                attrs,
                                "cx=\"{cx:.3}\" cy=\"{cy:.3}\" r=\"{end_radius:.3}\" fx=\"{fx:.3}\" fy=\"{fy:.3}\" fr=\"{start_radius:.3}\""
                            );
                            ("radialGradient", attrs)
                        }
                        ShadingKind::Sampled { .. } => {
                            self.warn("sampled shadings are not exported".to_string());
                            continue;
                        }
                    };
                    let mut def = String::new();
                    let _ = write!(
                        def,
                        "<{tag} id=\"{id}\" gradientUnits=\"userSpaceOnUse\" {attrs}>"
                    );
                    for (offset, colour) in &shading.stops {
                        let _ = write!(
                            def,
                            "<stop offset=\"{offset:.4}\" stop-color=\"{}\" stop-opacity=\"{:.3}\"/>",
                            hex(*colour),
                            colour[3]
                        );
                    }
                    let _ = write!(def, "</{tag}>");
                    self.defs.push_str(&def);
                    self.defs.push('\n');
                    let (x, y) = self.point(bbox.left as f32 / 1.0e6, bbox.top as f32 / 1.0e6);
                    let width = (bbox.right - bbox.left) as f32 / 1.0e6;
                    let height = (bbox.top - bbox.bottom) as f32 / 1.0e6;
                    let _ = write!(
                        self.body,
                        "<rect x=\"{x:.3}\" y=\"{y:.3}\" width=\"{width:.3}\" height=\"{height:.3}\" fill=\"url(#{id})\" opacity=\"{alpha:.3}\"{}/>\n",
                        Self::blend_attr(*blend)
                    );
                }
                DrawOp::Group {
                    alpha,
                    blend,
                    isolated,
                    knockout,
                    ops,
                    ..
                } => {
                    if *isolated || *knockout {
                        self.warn(
                            "isolated/knockout groups are approximated by a plain group"
                                .to_string(),
                        );
                    }
                    let _ = writeln!(
                        self.body,
                        "<g opacity=\"{alpha:.3}\"{}>",
                        Self::blend_attr(*blend)
                    );
                    self.emit(ops);
                    self.body.push_str("</g>\n");
                }
                DrawOp::CmykGroup { cmy, .. } => {
                    self.warn("CMYK groups are approximated by their CMY pass".to_string());
                    self.emit(cmy);
                }
                DrawOp::SoftMask {
                    mask,
                    luminance,
                    transfer,
                    backdrop,
                    ops,
                    ..
                } => {
                    if transfer.is_some() {
                        self.warn("soft mask transfer functions are not exported".to_string());
                    }
                    if backdrop.is_some() {
                        self.warn("soft mask backdrops are not exported".to_string());
                    }
                    let id = self.id("mask");
                    let _ = writeln!(
                        self.defs,
                        "<mask id=\"{id}\" maskUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"{w:.3}\" height=\"{h:.3}\" mask-type=\"{}\">",
                        if *luminance { "luminance" } else { "alpha" },
                        w = self.width,
                        h = self.height
                    );
                    let saved = std::mem::take(&mut self.body);
                    self.emit(mask.ops.as_slice());
                    let mask_body = std::mem::replace(&mut self.body, saved);
                    self.defs.push_str(&mask_body);
                    self.defs.push_str("</mask>\n");
                    let _ = writeln!(self.body, "<g mask=\"url(#{id})\">");
                    self.emit(ops);
                    self.body.push_str("</g>\n");
                }
                DrawOp::StencilMask { matrix, ops, .. } => {
                    if matrix_rotated_or_skewed(*matrix) {
                        self.warn(
                            "rotated or skewed stencil masks are approximated by their content"
                                .to_string(),
                        );
                    } else {
                        self.warn("stencil masks are approximated by their content".to_string());
                    }
                    self.emit(ops);
                }
                DrawOp::Clip {
                    bbox,
                    segments,
                    even_odd,
                    stroke,
                    ops,
                } => {
                    if stroke.is_some() {
                        self.warn("stroke clips are exported as fill clips".to_string());
                    }
                    let id = self.id("clip");
                    let data = self.clip_path_data(segments);
                    let shape = if data.is_empty() {
                        // A rectangular clip carries only its bbox.
                        let corners = [
                            self.point(bbox.left as f32 / 1.0e6, bbox.top as f32 / 1.0e6),
                            self.point(bbox.right as f32 / 1.0e6, bbox.top as f32 / 1.0e6),
                            self.point(bbox.left as f32 / 1.0e6, bbox.bottom as f32 / 1.0e6),
                            self.point(bbox.right as f32 / 1.0e6, bbox.bottom as f32 / 1.0e6),
                        ];
                        let x = corners.iter().map(|p| p.0).fold(f32::MAX, f32::min);
                        let y = corners.iter().map(|p| p.1).fold(f32::MAX, f32::min);
                        let x2 = corners.iter().map(|p| p.0).fold(f32::MIN, f32::max);
                        let y2 = corners.iter().map(|p| p.1).fold(f32::MIN, f32::max);
                        let mut shape = String::new();
                        let _ = write!(
                            shape,
                            "<rect x=\"{x:.3}\" y=\"{y:.3}\" width=\"{:.3}\" height=\"{:.3}\" />",
                            (x2 - x).max(0.0),
                            (y2 - y).max(0.0)
                        );
                        shape
                    } else {
                        let mut shape = String::new();
                        let _ = write!(
                            shape,
                            "<path d=\"{data}\" clip-rule=\"{}\" />",
                            if *even_odd { "evenodd" } else { "nonzero" }
                        );
                        shape
                    };
                    let _ = writeln!(
                        self.defs,
                        "<clipPath id=\"{id}\" clipPathUnits=\"userSpaceOnUse\">{shape}</clipPath>"
                    );
                    let _ = writeln!(self.body, "<g clip-path=\"url(#{id})\">");
                    self.emit(ops);
                    self.body.push_str("</g>\n");
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn outline_events_path(events: &[torcular_freetype::OutlineEvent]) -> String {
    use torcular_freetype::OutlineEvent;
    let mut out = String::new();
    let mut started = false;
    for event in events {
        match event {
            OutlineEvent::MoveTo(x, y) => {
                let sep = if started { " " } else { "" };
                let _ = write!(out, "{sep}M{x:.4} {y:.4}");
                started = true;
            }
            OutlineEvent::LineTo(x, y) => {
                let _ = write!(out, " L{x:.4} {y:.4}");
            }
            OutlineEvent::QuadTo(cx, cy, x, y) => {
                let _ = write!(out, " Q{cx:.4} {cy:.4} {x:.4} {y:.4}");
            }
            OutlineEvent::CubicTo(cx0, cy0, cx1, cy1, x, y) => {
                let _ = write!(out, " C{cx0:.4} {cy0:.4} {cx1:.4} {cy1:.4} {x:.4} {y:.4}");
            }
        }
    }
    out
}

struct SvgPen {
    out: String,
    started: bool,
}

impl OutlinePen for SvgPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let sep = if self.started { " " } else { "" };
        let _ = write!(self.out, "{sep}M{x:.4} {y:.4}");
        self.started = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let _ = write!(self.out, " L{x:.4} {y:.4}");
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let _ = write!(self.out, " Q{cx:.4} {cy:.4} {x:.4} {y:.4}");
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let _ = write!(
            self.out,
            " C{cx0:.4} {cy0:.4} {cx1:.4} {cy1:.4} {x:.4} {y:.4}"
        );
    }

    fn close(&mut self) {
        self.out.push_str(" Z");
    }
}

fn encode_image(image: &ImageData) -> Option<(&'static str, Vec<u8>)> {
    match &image.filter {
        ImageFilter::Dct => Some(("image/jpeg", image.data.as_ref().clone())),
        ImageFilter::Raw => {
            let rgba = to_rgba(image)?;
            let mut bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().ok()?;
                writer.write_image_data(&rgba).ok()?;
            }
            Some(("image/png", bytes))
        }
        _ => None,
    }
}

fn to_rgba(image: &ImageData) -> Option<Vec<u8>> {
    if image.bits_per_component != 8 {
        return None;
    }
    let width = image.width as usize;
    let height = image.height as usize;
    let mut out = Vec::with_capacity(width * height * 4);
    let data = image.data.as_ref();
    match image.color_space {
        ImageColorSpace::Gray => {
            if data.len() < width * height {
                return None;
            }
            for sample in &data[..width * height] {
                out.extend_from_slice(&[*sample, *sample, *sample, 255]);
            }
        }
        ImageColorSpace::Rgb => {
            if data.len() < width * height * 3 {
                return None;
            }
            for chunk in data[..width * height * 3].chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
        }
        ImageColorSpace::Cmyk => {
            if data.len() < width * height * 4 {
                return None;
            }
            for chunk in data[..width * height * 4].chunks_exact(4) {
                let rgb = torcular_display::cmyk::to_rgb(chunk[0], chunk[1], chunk[2], chunk[3]);
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        ImageColorSpace::Indexed => {
            let palette = image.palette.as_ref()?;
            if data.len() < width * height {
                return None;
            }
            for index in &data[..width * height] {
                let rgb = palette.get(usize::from(*index))?;
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }
    Some(out)
}

pub fn to_svg(list: &DisplayList, width: f32, height: f32, matrix: [f32; 6]) -> Svg {
    let mut ctx = Ctx::new(width.max(1.0), height.max(1.0), matrix);
    ctx.emit(&list.ops);
    let mut svg = String::new();
    let _ = write!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{width:.3}\" height=\"{height:.3}\" viewBox=\"0 0 {width:.3} {height:.3}\">\n",
        width = ctx.width,
        height = ctx.height
    );
    if !ctx.defs.is_empty() {
        svg.push_str("<defs>\n");
        svg.push_str(&ctx.defs);
        svg.push_str("</defs>\n");
    }
    svg.push_str(&ctx.body);
    svg.push_str("</svg>\n");
    Svg {
        svg,
        warnings: ctx.warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use torcular_display::{ShadingData, ShadingKind, TilingPatternData};

    fn image() -> ImageData {
        ImageData {
            lab: false,
            width: 1,
            height: 1,
            bits_per_component: 8,
            color_space: ImageColorSpace::Gray,
            filter: ImageFilter::Raw,
            data: Arc::new(vec![128]),
            palette: None,
            cmyk_palette: None,
            cmyk_palette_icc: None,
            palette_icc: None,
            palette_src: None,
            mask_ranges: None,
            decode: None,
            image_mask: false,
            smask: None,
            mask_image: None,
            matte: None,
            icc: None,
            interpolate: false,
        }
    }

    fn shading(kind: ShadingKind, matrix: [f32; 6]) -> ShadingData {
        ShadingData {
            kind,
            matrix,
            stops: vec![(0.0, [1.0, 0.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 1.0])],
            extend: [true, true],
            background: None,
            bbox: None,
            cmyk_stops: None,
            cmyk_background: None,
            cmyk_pixels: None,
            icc: None,
            source: None,
        }
    }

    fn svg_of(ops: Vec<DrawOp>) -> Svg {
        let list = DisplayList { ops };
        to_svg(&list, 100.0, 100.0, [1.0, 0.0, 0.0, -1.0, 0.0, 100.0])
    }

    #[test]
    fn rotated_image_uses_transform_without_warning() {
        let result = svg_of(vec![DrawOp::Image {
            bbox: torcular_layout::Rect::ZERO,
            image: Arc::new(image()),
            matrix: [1.0, 0.2, -0.1, 1.0, 5.0, 7.0],
            tint: None,
            ink: None,
            intent: 0,
            bpc: None,
            alpha: 1.0,
            blend: BlendMode::Normal,
        }]);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.svg.contains("transform=\"matrix("), "{}", result.svg);
    }

    #[test]
    fn rotated_image_under_rotated_page_uses_transform() {
        let list = DisplayList {
            ops: vec![DrawOp::Image {
                bbox: torcular_layout::Rect::ZERO,
                image: Arc::new(image()),
                matrix: [24.0, 0.0, 0.0, 24.0, 10.0, 20.0],
                tint: None,
                ink: None,
                intent: 0,
                bpc: None,
                alpha: 1.0,
                blend: BlendMode::Normal,
            }],
        };
        let result = to_svg(&list, 100.0, 100.0, [0.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.svg.contains("transform=\"matrix("), "{}", result.svg);
    }

    #[test]
    fn rotated_mask_pattern_and_shading_warn() {
        let result = svg_of(vec![
            DrawOp::StencilMask {
                mask: Arc::new(image()),
                matrix: [1.0, 0.25, 0.0, 1.0, 0.0, 0.0],
                bbox: torcular_layout::Rect::ZERO,
                alpha: 1.0,
                blend: BlendMode::Normal,
                ops: Vec::new(),
            },
            DrawOp::TilingPattern {
                bbox: torcular_layout::Rect::ZERO,
                pattern: Arc::new(TilingPatternData {
                    cell: Arc::new(DisplayList::default()),
                    matrix: [1.0, 0.0, 0.5, 1.0, 0.0, 0.0],
                    bbox: [0.0, 0.0, 10.0, 10.0],
                    x_step: 10.0,
                    y_step: 10.0,
                    colored: true,
                }),
                tint: None,
                alpha: 1.0,
                blend: BlendMode::Normal,
            },
            DrawOp::Shading {
                bbox: torcular_layout::Rect::ZERO,
                shading: Arc::new(shading(
                    ShadingKind::Axial {
                        start: [0.0, 0.0],
                        end: [10.0, 0.0],
                    },
                    [1.0, 0.3, -0.2, 1.0, 2.0, 3.0],
                )),
                alpha: 1.0,
                flip_y: false,
                blend: BlendMode::Normal,
            },
        ]);
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("rotated or skewed stencil masks")));
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("rotated or skewed tiling patterns")));
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("rotated or skewed shading transforms")));
    }
}
