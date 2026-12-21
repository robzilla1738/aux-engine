//! PDF page display lists and software vector rasterization.
//!
//! Spec: ISO 32000-1 §8 (graphics objects and operators), §8.3.3 (CTM),
//! §8.5 (paths), §8.7 (color), §9 (text objects), §7.8.2 (`XObjects`), and
//! §7.9 (page boxes and rotation). Text is collected as positioned runs with
//! approximate advances (no embedded font widths or glyph outlines); image
//! `XObjects`, inline images, shadings, and clipping are not rasterized.

use crate::bytestr::{decode_pdf_text, is_ws, read_hex, read_literal};
use crate::document::{PageRecord, Pdf, Value, dict_get, dict_name, parse_document, value_as_f64};
use crate::error::PdfError;

/// Maximum rasterized page edge in pixels.
pub const MAX_RASTER_EDGE: u32 = 8_192;
/// Maximum rasterized page area in pixels.
pub const MAX_RASTER_PIXELS: usize = 16_000_000;
/// Maximum path operations and text runs collected for one page.
pub const MAX_DISPLAY_ITEMS: usize = 65_536;

const MAX_FORM_DEPTH: usize = 8;
const MAX_ARRAY_DEPTH: usize = 8;

/// A point in page space (PDF coordinates after the CTM, origin bottom-left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
}

/// One path construction command in page space.
#[derive(Debug, Clone, PartialEq)]
pub enum PathCommand {
    /// Move to a new subpath.
    MoveTo(Point),
    /// Line to a point.
    LineTo(Point),
    /// Cubic Bezier with two control points and an endpoint.
    CurveTo(Point, Point, Point),
    /// Close the current subpath.
    Close,
}

/// Vector path made of page-space commands.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Path {
    /// Construction commands in order.
    pub commands: Vec<PathCommand>,
}

impl Path {
    /// Whether the path has no commands.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

/// Filled or stroked path with resolved color.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawOp {
    /// Fill using the nonzero or even-odd rule.
    FillPath {
        /// Path geometry.
        path: Path,
        /// RGB color components in `0..=1`.
        color: [f32; 3],
        /// Alpha in `0..=1`.
        alpha: f32,
        /// Even-odd rule when true, nonzero winding when false.
        even_odd: bool,
    },
    /// Stroke with round pixel coverage approximation.
    StrokePath {
        /// Path geometry.
        path: Path,
        /// RGB color components in `0..=1`.
        color: [f32; 3],
        /// Alpha in `0..=1`.
        alpha: f32,
        /// Line width in page units.
        width: f64,
    },
}

/// One positioned text chunk emitted by a showing operator.
#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    /// Decoded text.
    pub text: String,
    /// Page-space X of the text origin.
    pub x: f64,
    /// Page-space Y of the text origin.
    pub y: f64,
    /// Current font resource name.
    pub font: String,
    /// Current font size.
    pub font_size: f64,
}

/// Page-sized vector display list.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayList {
    /// Visible width in points after rotation.
    pub width: f64,
    /// Visible height in points after rotation.
    pub height: f64,
    /// Normalized page rotation in degrees (`0`, `90`, `180`, `270`).
    pub rotation: i32,
    /// Page box `[x0, y0, x1, y1]` in PDF coordinates.
    pub page_box: [f64; 4],
    /// Vector drawing operations in content-stream order.
    pub operations: Vec<DrawOp>,
    /// Positioned text runs in content-stream order.
    pub text_runs: Vec<TextRun>,
    /// Image `XObjects` or inline images skipped because images are not rendered.
    pub images_skipped: usize,
    /// Clipping operators ignored by the rasterizer.
    pub clips_ignored: usize,
}

/// Rasterized page in straight RGBA8 with a white background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterPage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl RasterPage {
    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Row-major straight RGBA8 pixels.
    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// One pixel, or `None` when out of bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = (usize::try_from(y).ok()? * usize::try_from(self.width).ok()?
            + usize::try_from(x).ok()?)
        .checked_mul(4)?;
        let pixel = self.rgba.get(index..index + 4)?;
        Some([pixel[0], pixel[1], pixel[2], pixel[3]])
    }
}

/// Number of pages in the document.
///
/// # Errors
/// Returns [`PdfError`] for malformed PDFs.
pub fn page_count(pdf: &[u8]) -> Result<usize, PdfError> {
    let mut document = parse_document(pdf)?;
    Ok(document.pages()?.len())
}

/// Builds the vector display list for `page_index` (zero-based).
///
/// # Errors
/// Returns [`PdfError`] for malformed PDFs, a missing page, unsupported
/// inline images, or content exceeding internal bounds.
pub fn page_display_list(pdf: &[u8], page_index: usize) -> Result<DisplayList, PdfError> {
    let mut document = parse_document(pdf)?;
    let pages = document.pages()?;
    let page = pages
        .get(page_index)
        .cloned()
        .ok_or(PdfError::Invalid("page index"))?;
    build_page(&mut document, &page)
}

/// Renders `page_index` at `scale` pixels per point into RGBA8.
///
/// # Errors
/// Returns [`PdfError`] for malformed PDFs, a missing page, a non-positive or
/// non-finite scale, or a raster exceeding [`MAX_RASTER_EDGE`] /
/// [`MAX_RASTER_PIXELS`].
pub fn render_page(pdf: &[u8], page_index: usize, scale: f64) -> Result<RasterPage, PdfError> {
    if !scale.is_finite() || scale <= 0.0 || scale > 8.0 {
        return Err(PdfError::Invalid("scale"));
    }
    let display = page_display_list(pdf, page_index)?;
    rasterize(&display, scale)
}

fn build_page(document: &mut Pdf<'_>, page: &PageRecord) -> Result<DisplayList, PdfError> {
    let (page_box, rotation) = visible_box(page)?;
    let raw_width = page_box[2] - page_box[0];
    let raw_height = page_box[3] - page_box[1];
    let (width, height) = if matches!(rotation, 90 | 270) {
        (raw_height, raw_width)
    } else {
        (raw_width, raw_height)
    };
    let mut builder = Builder::default();
    for &(id, generation) in &page.contents {
        let value = document.load(id, generation, &mut Vec::new())?;
        let Value::Stream(_dict, data) = value else {
            return Err(PdfError::Invalid("contents"));
        };
        let state = GraphicsState::default();
        interpret_content(document, &data, &page.resources, state, 0, &mut builder)?;
    }
    Ok(DisplayList {
        width,
        height,
        rotation,
        page_box,
        operations: builder.operations,
        text_runs: builder.text_runs,
        images_skipped: builder.images_skipped,
        clips_ignored: builder.clips_ignored,
    })
}

fn visible_box(page: &PageRecord) -> Result<([f64; 4], i32), PdfError> {
    let media = page.media_box;
    let (box_, rotation) = match page.crop_box {
        Some(crop) => {
            let x0 = media[0].max(crop[0]);
            let y0 = media[1].max(crop[1]);
            let x1 = media[2].min(crop[2]);
            let y1 = media[3].min(crop[3]);
            if x1 <= x0 || y1 <= y0 {
                return Err(PdfError::Invalid("CropBox"));
            }
            ([x0, y0, x1, y1], page.rotate.rem_euclid(360))
        }
        None => (media, page.rotate.rem_euclid(360)),
    };
    if !matches!(rotation, 0 | 90 | 180 | 270) {
        return Err(PdfError::Invalid("Rotate"));
    }
    Ok((box_, rotation))
}

#[derive(Debug, Clone)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Returns `self * other`: applies `other`, then `self`.
    fn mul(&self, other: &Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.e * other.a + self.f * other.c + other.e,
            f: self.e * other.b + self.f * other.d + other.f,
        }
    }

    fn translate(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    fn apply(&self, x: f64, y: f64) -> Point {
        Point {
            x: self.a * x + self.c * y + self.e,
            y: self.b * x + self.d * y + self.f,
        }
    }
}

#[derive(Debug, Clone)]
struct GraphicsState {
    ctm: Matrix,
    fill: [f32; 3],
    stroke: [f32; 3],
    line_width: f64,
    font_name: String,
    font_size: f64,
    char_spacing: f64,
    word_spacing: f64,
    horizontal_scale: f64,
    leading: f64,
    text_matrix: Matrix,
    line_matrix: Matrix,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: Matrix::identity(),
            fill: [0.0, 0.0, 0.0],
            stroke: [0.0, 0.0, 0.0],
            line_width: 1.0,
            font_name: String::new(),
            font_size: 12.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horizontal_scale: 1.0,
            leading: 0.0,
            text_matrix: Matrix::identity(),
            line_matrix: Matrix::identity(),
        }
    }
}

#[derive(Debug, Clone)]
struct PathState {
    path: Path,
    current: Option<Point>,
    start: Option<Point>,
}

impl PathState {
    fn new() -> Self {
        Self {
            path: Path::default(),
            current: None,
            start: None,
        }
    }

    fn clear(&mut self) {
        self.path.commands.clear();
        self.current = None;
        self.start = None;
    }
}

#[derive(Debug, Default)]
struct Builder {
    operations: Vec<DrawOp>,
    text_runs: Vec<TextRun>,
    images_skipped: usize,
    clips_ignored: usize,
}

#[derive(Debug)]
enum Operand {
    Number(f64),
    Name(String),
    Bytes(Vec<u8>),
    Array(Vec<Operand>),
}

impl Operand {
    fn number(&self) -> Result<f64, PdfError> {
        match self {
            Self::Number(value) => Ok(*value),
            _ => Err(PdfError::Invalid("operand")),
        }
    }

    fn name(&self) -> Result<&str, PdfError> {
        match self {
            Self::Name(value) => Ok(value),
            _ => Err(PdfError::Invalid("operand")),
        }
    }

    fn bytes(&self) -> Result<&[u8], PdfError> {
        match self {
            Self::Bytes(value) => Ok(value),
            _ => Err(PdfError::Invalid("operand")),
        }
    }
}

#[allow(clippy::too_many_lines)]
fn interpret_content(
    document: &mut Pdf<'_>,
    content: &[u8],
    resources: &[(String, Value)],
    mut state: GraphicsState,
    depth: usize,
    builder: &mut Builder,
) -> Result<(), PdfError> {
    if depth > MAX_FORM_DEPTH {
        return Err(PdfError::Limit("form depth"));
    }
    let mut stack: Vec<GraphicsState> = Vec::new();
    let mut path = PathState::new();
    let mut operands: Vec<Operand> = Vec::new();
    let mut pos = 0_usize;
    while pos < content.len() {
        skip_ws_comments(content, &mut pos)?;
        let Some(byte) = content.get(pos).copied() else {
            break;
        };
        if is_operand_start(byte) {
            operands.push(read_operand(content, &mut pos, 0)?);
            if operands.len() > 32 {
                return Err(PdfError::Limit("operands"));
            }
            continue;
        }
        if !is_regular(byte) {
            return Err(PdfError::Invalid("content"));
        }
        let word = read_operator(content, &mut pos)?;
        apply_operator(
            document, &word, &operands, resources, &mut state, &mut stack, &mut path, depth,
            builder,
        )?;
        operands.clear();
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn apply_operator(
    document: &mut Pdf<'_>,
    word: &str,
    operands: &[Operand],
    resources: &[(String, Value)],
    state: &mut GraphicsState,
    stack: &mut Vec<GraphicsState>,
    path: &mut PathState,
    depth: usize,
    builder: &mut Builder,
) -> Result<(), PdfError> {
    match word {
        "q" => stack.push(state.clone()),
        "Q" => {
            *state = stack.pop().ok_or(PdfError::Invalid("Q"))?;
        }
        "cm" => {
            let m = read_matrix(operands, 0)?;
            state.ctm = m.mul(&state.ctm);
        }
        "w" => {
            let width = number_at(operands, 0)?;
            if width < 0.0 {
                return Err(PdfError::Invalid("line width"));
            }
            state.line_width = width;
        }
        "g" => {
            let gray = component(number_at(operands, 0)?);
            state.fill = [gray; 3];
        }
        "G" => {
            let gray = component(number_at(operands, 0)?);
            state.stroke = [gray; 3];
        }
        "rg" => {
            state.fill = [
                component(number_at(operands, 0)?),
                component(number_at(operands, 1)?),
                component(number_at(operands, 2)?),
            ];
        }
        "RG" => {
            state.stroke = [
                component(number_at(operands, 0)?),
                component(number_at(operands, 1)?),
                component(number_at(operands, 2)?),
            ];
        }
        "k" => {
            state.fill = cmyk_to_rgb(
                number_at(operands, 0)?,
                number_at(operands, 1)?,
                number_at(operands, 2)?,
                number_at(operands, 3)?,
            );
        }
        "K" => {
            state.stroke = cmyk_to_rgb(
                number_at(operands, 0)?,
                number_at(operands, 1)?,
                number_at(operands, 2)?,
                number_at(operands, 3)?,
            );
        }
        "sc" | "scn" | "SC" | "SCN" => {
            let color = match operands {
                [Operand::Number(gray)] => [component(*gray); 3],
                [Operand::Number(r), Operand::Number(g), Operand::Number(b)] => {
                    [component(*r), component(*g), component(*b)]
                }
                [
                    Operand::Number(c),
                    Operand::Number(m),
                    Operand::Number(y),
                    Operand::Number(k),
                ] => cmyk_to_rgb(*c, *m, *y, *k),
                _ => return Ok(()),
            };
            if word.ends_with('C') {
                state.stroke = color;
            } else {
                state.fill = color;
            }
        }
        "m" => {
            let point = state
                .ctm
                .apply(number_at(operands, 0)?, number_at(operands, 1)?);
            path.path.commands.push(PathCommand::MoveTo(point));
            path.current = Some(point);
            path.start = Some(point);
        }
        "l" => {
            let point = state
                .ctm
                .apply(number_at(operands, 0)?, number_at(operands, 1)?);
            if path.current.is_none() {
                return Err(PdfError::Invalid("path"));
            }
            path.path.commands.push(PathCommand::LineTo(point));
            path.current = Some(point);
        }
        "c" => {
            let c1 = state
                .ctm
                .apply(number_at(operands, 0)?, number_at(operands, 1)?);
            let c2 = state
                .ctm
                .apply(number_at(operands, 2)?, number_at(operands, 3)?);
            let end = state
                .ctm
                .apply(number_at(operands, 4)?, number_at(operands, 5)?);
            path.path.commands.push(PathCommand::CurveTo(c1, c2, end));
            path.current = Some(end);
        }
        "v" => {
            let current = path.current.ok_or(PdfError::Invalid("path"))?;
            let c2 = state
                .ctm
                .apply(number_at(operands, 0)?, number_at(operands, 1)?);
            let end = state
                .ctm
                .apply(number_at(operands, 2)?, number_at(operands, 3)?);
            path.path
                .commands
                .push(PathCommand::CurveTo(current, c2, end));
            path.current = Some(end);
        }
        "y" => {
            let c1 = state
                .ctm
                .apply(number_at(operands, 0)?, number_at(operands, 1)?);
            let end = state
                .ctm
                .apply(number_at(operands, 2)?, number_at(operands, 3)?);
            path.path.commands.push(PathCommand::CurveTo(c1, end, end));
            path.current = Some(end);
        }
        "re" => {
            let x = number_at(operands, 0)?;
            let y = number_at(operands, 1)?;
            let w = number_at(operands, 2)?;
            let h = number_at(operands, 3)?;
            let [p0, p1, p2, p3] = [
                state.ctm.apply(x, y),
                state.ctm.apply(x + w, y),
                state.ctm.apply(x + w, y + h),
                state.ctm.apply(x, y + h),
            ];
            path.path.commands.push(PathCommand::MoveTo(p0));
            path.path.commands.push(PathCommand::LineTo(p1));
            path.path.commands.push(PathCommand::LineTo(p2));
            path.path.commands.push(PathCommand::LineTo(p3));
            path.path.commands.push(PathCommand::Close);
            path.current = Some(p0);
            path.start = Some(p0);
        }
        "h" => close_subpath(path),
        "f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*" | "n" => {
            let closes = matches!(word, "s" | "b" | "b*");
            if closes {
                close_subpath(path);
            }
            let fill = matches!(word, "f" | "F" | "f*" | "B" | "B*" | "b" | "b*");
            let stroke = matches!(word, "S" | "s" | "B" | "B*" | "b" | "b*");
            let even_odd = matches!(word, "f*" | "B*" | "b*");
            if !path.path.is_empty() && (fill || stroke) {
                if builder.operations.len() >= MAX_DISPLAY_ITEMS {
                    return Err(PdfError::Limit("display list"));
                }
                if fill {
                    builder.operations.push(DrawOp::FillPath {
                        path: path.path.clone(),
                        color: state.fill,
                        alpha: 1.0,
                        even_odd,
                    });
                    if builder.operations.len() >= MAX_DISPLAY_ITEMS {
                        return Err(PdfError::Limit("display list"));
                    }
                }
                if stroke {
                    builder.operations.push(DrawOp::StrokePath {
                        path: path.path.clone(),
                        color: state.stroke,
                        alpha: 1.0,
                        width: state.line_width,
                    });
                }
            }
            path.clear();
        }
        "W" | "W*" => {
            builder.clips_ignored = builder.clips_ignored.saturating_add(1);
        }
        "BT" => {
            state.text_matrix = Matrix::identity();
            state.line_matrix = Matrix::identity();
        }
        "Tf" => {
            name_at(operands, 0)?.clone_into(&mut state.font_name);
            state.font_size = number_at(operands, 1)?;
        }
        "Tc" => state.char_spacing = number_at(operands, 0)?,
        "Tw" => state.word_spacing = number_at(operands, 0)?,
        "Tz" => state.horizontal_scale = number_at(operands, 0)? / 100.0,
        "TL" => state.leading = number_at(operands, 0)?,
        "Td" => {
            let tx = number_at(operands, 0)?;
            let ty = number_at(operands, 1)?;
            state.line_matrix = Matrix::translate(tx, ty).mul(&state.line_matrix);
            state.text_matrix = state.line_matrix.clone();
        }
        "TD" => {
            let tx = number_at(operands, 0)?;
            let ty = number_at(operands, 1)?;
            state.leading = -ty;
            state.line_matrix = Matrix::translate(tx, ty).mul(&state.line_matrix);
            state.text_matrix = state.line_matrix.clone();
        }
        "Tm" => {
            let matrix = read_matrix(operands, 0)?;
            state.line_matrix = matrix.clone();
            state.text_matrix = matrix;
        }
        "T*" => next_line(state),
        "Tj" => show_bytes(state, bytes_at(operands, 0)?, builder)?,
        "'" => {
            next_line(state);
            show_bytes(state, bytes_at(operands, 0)?, builder)?;
        }
        "\"" => {
            state.word_spacing = number_at(operands, 0)?;
            state.char_spacing = number_at(operands, 1)?;
            next_line(state);
            show_bytes(state, bytes_at(operands, 2)?, builder)?;
        }
        "TJ" => {
            let Some(Operand::Array(items)) = operands.first() else {
                return Err(PdfError::Invalid("TJ"));
            };
            for item in items {
                match item {
                    Operand::Bytes(bytes) => show_bytes(state, bytes, builder)?,
                    Operand::Number(adjust) => {
                        let shift = -adjust / 1000.0 * state.font_size * state.horizontal_scale;
                        state.text_matrix = Matrix::translate(shift, 0.0).mul(&state.text_matrix);
                    }
                    _ => return Err(PdfError::Invalid("TJ")),
                }
            }
        }
        "Do" => {
            let name = name_at(operands, 0)?;
            draw_xobject(document, name, resources, state, path, depth, builder)?;
        }
        "BI" => return Err(PdfError::Unsupported("inline image")),
        _ => {}
    }
    Ok(())
}

fn close_subpath(path: &mut PathState) {
    if let Some(start) = path.start {
        path.path.commands.push(PathCommand::Close);
        path.current = Some(start);
    }
}

fn next_line(state: &mut GraphicsState) {
    state.line_matrix = Matrix::translate(0.0, -state.leading).mul(&state.line_matrix);
    state.text_matrix = state.line_matrix.clone();
}

#[allow(clippy::too_many_arguments)]
fn draw_xobject(
    document: &mut Pdf<'_>,
    name: &str,
    resources: &[(String, Value)],
    state: &mut GraphicsState,
    path: &mut PathState,
    depth: usize,
    builder: &mut Builder,
) -> Result<(), PdfError> {
    let Some(Value::Dict(xobjects)) = dict_get(resources, "XObject") else {
        return Err(PdfError::Invalid("XObject"));
    };
    let (id, generation) = match dict_get(xobjects, name) {
        Some(Value::Ref(id, generation)) => (*id, *generation),
        _ => return Err(PdfError::Invalid("XObject")),
    };
    let value = document.load(id, generation, &mut Vec::new())?;
    let Value::Stream(dict, data) = value else {
        return Err(PdfError::Invalid("XObject"));
    };
    match dict_name(&dict, "Subtype") {
        Some("Form") => {
            let form_resources = match dict_get(&dict, "Resources") {
                Some(Value::Dict(entries)) => entries.clone(),
                _ => resources.to_vec(),
            };
            let matrix = match dict_get(&dict, "Matrix") {
                Some(value) => matrix_from_value(value)?,
                None => Matrix::identity(),
            };
            let mut inner = state.clone();
            inner.ctm = matrix.mul(&inner.ctm);
            let saved_path = std::mem::replace(path, PathState::new());
            let result =
                interpret_content(document, &data, &form_resources, inner, depth + 1, builder);
            *path = saved_path;
            result
        }
        Some("Image") => {
            builder.images_skipped = builder.images_skipped.saturating_add(1);
            Ok(())
        }
        _ => Ok(()),
    }
}

#[allow(clippy::cast_precision_loss)]
fn show_bytes(
    state: &mut GraphicsState,
    bytes: &[u8],
    builder: &mut Builder,
) -> Result<(), PdfError> {
    let text = decode_pdf_text(bytes)?;
    let origin = state.ctm.apply(state.text_matrix.e, state.text_matrix.f);
    if !text.is_empty() {
        if builder.text_runs.len() >= MAX_DISPLAY_ITEMS {
            return Err(PdfError::Limit("text runs"));
        }
        builder.text_runs.push(TextRun {
            text: text.clone(),
            x: origin.x,
            y: origin.y,
            font: state.font_name.clone(),
            font_size: state.font_size,
        });
    }
    let advance = text.chars().count() as f64 * state.font_size * 0.5 * state.horizontal_scale
        + bytes.len() as f64 * (state.char_spacing / 1000.0);
    state.text_matrix = Matrix::translate(advance, 0.0).mul(&state.text_matrix);
    Ok(())
}

fn read_matrix(operands: &[Operand], start: usize) -> Result<Matrix, PdfError> {
    Ok(Matrix {
        a: number_at(operands, start)?,
        b: number_at(operands, start + 1)?,
        c: number_at(operands, start + 2)?,
        d: number_at(operands, start + 3)?,
        e: number_at(operands, start + 4)?,
        f: number_at(operands, start + 5)?,
    })
}

fn matrix_from_value(value: &Value) -> Result<Matrix, PdfError> {
    let Value::Array(items) = value else {
        return Err(PdfError::Invalid("Matrix"));
    };
    if items.len() != 6 {
        return Err(PdfError::Invalid("Matrix"));
    }
    let mut numbers = [0.0_f64; 6];
    for (slot, item) in numbers.iter_mut().zip(items) {
        *slot = value_as_f64(item)?;
    }
    Ok(Matrix {
        a: numbers[0],
        b: numbers[1],
        c: numbers[2],
        d: numbers[3],
        e: numbers[4],
        f: numbers[5],
    })
}

fn number_at(operands: &[Operand], index: usize) -> Result<f64, PdfError> {
    operands
        .get(index)
        .ok_or(PdfError::Invalid("operands"))?
        .number()
}

fn name_at(operands: &[Operand], index: usize) -> Result<&str, PdfError> {
    operands
        .get(index)
        .ok_or(PdfError::Invalid("operands"))?
        .name()
}

fn bytes_at(operands: &[Operand], index: usize) -> Result<&[u8], PdfError> {
    operands
        .get(index)
        .ok_or(PdfError::Invalid("operands"))?
        .bytes()
}

fn component(value: f64) -> f32 {
    if value.is_finite() {
        #[allow(clippy::cast_possible_truncation)]
        let value = value as f32;
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> [f32; 3] {
    let c = c.clamp(0.0, 1.0);
    let m = m.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let k = k.clamp(0.0, 1.0);
    [
        component((1.0 - c) * (1.0 - k)),
        component((1.0 - m) * (1.0 - k)),
        component((1.0 - y) * (1.0 - k)),
    ]
}

fn is_operand_start(byte: u8) -> bool {
    matches!(byte, b'(' | b'<' | b'[' | b'/' | b'+' | b'-' | b'.') || byte.is_ascii_digit()
}

fn is_regular(byte: u8) -> bool {
    !is_ws(byte)
        && !matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn skip_ws_comments(bytes: &[u8], pos: &mut usize) -> Result<(), PdfError> {
    loop {
        let Some(byte) = bytes.get(*pos).copied() else {
            return Ok(());
        };
        if is_ws(byte) {
            *pos += 1;
            continue;
        }
        if byte == b'%' {
            *pos += 1;
            while let Some(next) = bytes.get(*pos).copied() {
                *pos += 1;
                if next == b'\n' || next == b'\r' {
                    break;
                }
            }
            continue;
        }
        return Ok(());
    }
}

fn read_operator(bytes: &[u8], pos: &mut usize) -> Result<String, PdfError> {
    let start = *pos;
    while bytes.get(*pos).is_some_and(|byte| is_regular(*byte)) {
        *pos += 1;
        if *pos - start > 64 {
            return Err(PdfError::Limit("operator"));
        }
    }
    if *pos == start {
        return Err(PdfError::Invalid("content"));
    }
    let slice = bytes.get(start..*pos).ok_or(PdfError::Invalid("content"))?;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| PdfError::Invalid("operator"))
}

fn read_operand(bytes: &[u8], pos: &mut usize, depth: usize) -> Result<Operand, PdfError> {
    if depth > MAX_ARRAY_DEPTH {
        return Err(PdfError::Limit("array"));
    }
    skip_ws_comments(bytes, pos)?;
    let byte = *bytes.get(*pos).ok_or(PdfError::Truncated("operand"))?;
    match byte {
        b'(' => Ok(Operand::Bytes(read_literal(bytes, pos)?)),
        b'<' => {
            if bytes.get(*pos + 1) == Some(&b'<') {
                return Err(PdfError::Unsupported("content dictionary"));
            }
            Ok(Operand::Bytes(read_hex(bytes, pos)?))
        }
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws_comments(bytes, pos)?;
                let next = *bytes.get(*pos).ok_or(PdfError::Truncated("array"))?;
                if next == b']' {
                    *pos += 1;
                    break;
                }
                if items.len() >= 64 {
                    return Err(PdfError::Limit("array"));
                }
                items.push(read_operand(bytes, pos, depth + 1)?);
            }
            Ok(Operand::Array(items))
        }
        b'/' => {
            *pos += 1;
            let mut name = String::new();
            while let Some(next) = bytes.get(*pos).copied() {
                if !is_regular(next) {
                    break;
                }
                *pos += 1;
                if name.len() >= 128 {
                    return Err(PdfError::Limit("name"));
                }
                if next == b'#' {
                    let hi = hex_nibble(*bytes.get(*pos).ok_or(PdfError::Truncated("name"))?)?;
                    *pos += 1;
                    let lo = hex_nibble(*bytes.get(*pos).ok_or(PdfError::Truncated("name"))?)?;
                    *pos += 1;
                    name.push(char::from((hi << 4) | lo));
                } else {
                    name.push(char::from(next));
                }
            }
            Ok(Operand::Name(name))
        }
        b'+' | b'-' | b'.' | b'0'..=b'9' => {
            let start = *pos;
            if matches!(bytes.get(*pos), Some(b'+' | b'-')) {
                *pos += 1;
            }
            while bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
                *pos += 1;
            }
            if bytes.get(*pos) == Some(&b'.') {
                *pos += 1;
                while bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
                    *pos += 1;
                }
            }
            if matches!(bytes.get(*pos), Some(b'e' | b'E')) {
                *pos += 1;
                if matches!(bytes.get(*pos), Some(b'+' | b'-')) {
                    *pos += 1;
                }
                let exponent_start = *pos;
                while bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
                    *pos += 1;
                }
                if *pos == exponent_start {
                    return Err(PdfError::Invalid("number"));
                }
            }
            let text =
                std::str::from_utf8(bytes.get(start..*pos).ok_or(PdfError::Invalid("number"))?)
                    .map_err(|_| PdfError::Invalid("number"))?;
            let value = text
                .parse::<f64>()
                .map_err(|_| PdfError::Invalid("number"))?;
            if !value.is_finite() {
                return Err(PdfError::Invalid("number"));
            }
            Ok(Operand::Number(value))
        }
        _ => Err(PdfError::Invalid("operand")),
    }
}

fn hex_nibble(byte: u8) -> Result<u8, PdfError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(PdfError::Invalid("name")),
    }
}

fn rasterize(display: &DisplayList, scale: f64) -> Result<RasterPage, PdfError> {
    let width_f = display.width * scale;
    let height_f = display.height * scale;
    if !width_f.is_finite() || !height_f.is_finite() || width_f <= 0.0 || height_f <= 0.0 {
        return Err(PdfError::Invalid("page size"));
    }
    let width_u = width_f.ceil();
    let height_u = height_f.ceil();
    if width_u > f64::from(MAX_RASTER_EDGE) || height_u > f64::from(MAX_RASTER_EDGE) {
        return Err(PdfError::Limit("raster edge"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let width = width_u as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let height = height_u as u32;
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .filter(|count| *count > 0 && *count <= MAX_RASTER_PIXELS)
        .ok_or(PdfError::Limit("raster pixels"))?;
    let mut rgba = vec![255_u8; pixels * 4];
    let mapper = Mapper {
        page_box: display.page_box,
        rotation: display.rotation,
        scale,
        width: usize::try_from(width).map_err(|_| PdfError::Limit("raster"))?,
        height: usize::try_from(height).map_err(|_| PdfError::Limit("raster"))?,
    };
    for operation in &display.operations {
        match operation {
            DrawOp::FillPath {
                path,
                color,
                alpha,
                even_odd,
            } => {
                let polygons = flatten_path(path, &mapper);
                fill_polygons(&mut rgba, &mapper, &polygons, *color, *alpha, *even_odd);
            }
            DrawOp::StrokePath {
                path,
                color,
                alpha,
                width,
            } => {
                let polylines = flatten_path(path, &mapper);
                stroke_polylines(&mut rgba, &mapper, &polylines, *color, *alpha, *width);
            }
        }
    }
    Ok(RasterPage {
        width,
        height,
        rgba,
    })
}

struct Mapper {
    page_box: [f64; 4],
    rotation: i32,
    scale: f64,
    width: usize,
    height: usize,
}

impl Mapper {
    fn map(&self, point: Point) -> (f64, f64) {
        let [x0, y0, x1, y1] = self.page_box;
        let width = x1 - x0;
        let height = y1 - y0;
        let u = point.x - x0;
        let v = point.y - y0;
        let (rx, ry) = match self.rotation {
            90 => (v, u),
            180 => (width - u, v),
            270 => (height - v, width - u),
            _ => (u, height - v),
        };
        (rx * self.scale, ry * self.scale)
    }
}

#[allow(clippy::cast_precision_loss)]
fn flatten_path(path: &Path, mapper: &Mapper) -> Vec<Vec<Point>> {
    let mut polygons: Vec<Vec<Point>> = Vec::new();
    let mut current: Option<Point> = None;
    let mut start: Option<Point> = None;
    for command in &path.commands {
        match command {
            PathCommand::MoveTo(point) => {
                let screen = map_point(*point, mapper);
                polygons.push(vec![screen]);
                current = Some(screen);
                start = Some(screen);
            }
            PathCommand::LineTo(point) => {
                let screen = map_point(*point, mapper);
                if let Some(polygon) = polygons.last_mut() {
                    polygon.push(screen);
                }
                current = Some(screen);
            }
            PathCommand::CurveTo(c1, c2, end) => {
                if let Some(from) = current {
                    let p1 = map_point(*c1, mapper);
                    let p2 = map_point(*c2, mapper);
                    let p3 = map_point(*end, mapper);
                    let control_length = distance(from, p1) + distance(p1, p2) + distance(p2, p3);
                    let steps = steps_for(control_length);
                    if let Some(polygon) = polygons.last_mut() {
                        for step in 1..=steps {
                            let t = step as f64 / steps as f64;
                            polygon.push(cubic(from, p1, p2, p3, t));
                        }
                    }
                    current = Some(p3);
                }
            }
            PathCommand::Close => {
                if let Some(point) = start {
                    current = Some(point);
                    if let Some(polygon) = polygons.last_mut()
                        && polygon.len() >= 2
                        && distance(polygon[0], point) > 1e-9
                    {
                        polygon.push(point);
                    }
                }
            }
        }
    }
    polygons.retain(|polygon| polygon.len() >= 2);
    polygons
}

fn map_point(point: Point, mapper: &Mapper) -> Point {
    let (x, y) = mapper.map(point);
    Point { x, y }
}

fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

fn steps_for(length: f64) -> usize {
    if !length.is_finite() || length <= 0.0 {
        return 1;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let steps = (length / 4.0).ceil() as usize;
    steps.clamp(2, 64)
}

fn cubic(p0: Point, p1: Point, p2: Point, p3: Point, t: f64) -> Point {
    let mt = 1.0 - t;
    let w0 = mt * mt * mt;
    let w1 = 3.0 * mt * mt * t;
    let w2 = 3.0 * mt * t * t;
    let w3 = t * t * t;
    Point {
        x: w0 * p0.x + w1 * p1.x + w2 * p2.x + w3 * p3.x,
        y: w0 * p0.y + w1 * p1.y + w2 * p2.y + w3 * p3.y,
    }
}

#[allow(clippy::cast_precision_loss)]
fn fill_polygons(
    rgba: &mut [u8],
    mapper: &Mapper,
    polygons: &[Vec<Point>],
    color: [f32; 3],
    alpha: f32,
    even_odd: bool,
) {
    let mut edges: Vec<(Point, Point)> = Vec::new();
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for polygon in polygons {
        let Some(first) = polygon.first().copied() else {
            continue;
        };
        let mut previous = first;
        for &point in polygon.iter().skip(1) {
            if (previous.y - point.y).abs() > 1e-12 {
                edges.push((previous, point));
                min_y = min_y.min(previous.y).min(point.y);
                max_y = max_y.max(previous.y).max(point.y);
            }
            previous = point;
        }
        if (previous.y - first.y).abs() > 1e-12 {
            edges.push((previous, first));
            min_y = min_y.min(previous.y).min(first.y);
            max_y = max_y.max(previous.y).max(first.y);
        }
    }
    if edges.is_empty() || !min_y.is_finite() || !max_y.is_finite() {
        return;
    }
    let row_start = scan_row(min_y - 0.5, mapper.height);
    let row_end = scan_row(max_y - 0.5, mapper.height);
    let source = color_to_rgba(color, alpha);
    let mut crossings: Vec<(f64, i32)> = Vec::new();
    for row in row_start..=row_end {
        let y = row as f64 + 0.5;
        crossings.clear();
        for &(p0, p1) in &edges {
            let (low, high, direction) = if p0.y < p1.y {
                (p0, p1, 1_i32)
            } else {
                (p1, p0, -1_i32)
            };
            if y >= low.y && y < high.y {
                let t = (y - low.y) / (high.y - low.y);
                crossings.push((low.x + t * (high.x - low.x), direction));
            }
        }
        if crossings.len() < 2 {
            continue;
        }
        crossings.sort_by(|left, right| left.0.total_cmp(&right.0));
        if even_odd {
            let mut index = 0_usize;
            while index + 1 < crossings.len() {
                let start = crossings[index].0;
                let end = crossings[index + 1].0;
                fill_span(rgba, mapper, row, start, end, source);
                index += 2;
            }
        } else {
            let mut winding = 0_i32;
            let mut span_start = 0.0_f64;
            for &(x, direction) in &crossings {
                let previous = winding;
                winding += direction;
                if previous == 0 && winding != 0 {
                    span_start = x;
                } else if previous != 0 && winding == 0 {
                    fill_span(rgba, mapper, row, span_start, x, source);
                }
            }
        }
    }
}

fn scan_row(value: f64, height: usize) -> usize {
    if !value.is_finite() {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let row = value.floor() as i64;
    let max_row = i64::try_from(height).unwrap_or(i64::MAX);
    usize::try_from(row.clamp(0, max_row)).unwrap_or(0)
}

fn fill_span(rgba: &mut [u8], mapper: &Mapper, row: usize, start: f64, end: f64, source: [u8; 4]) {
    if !start.is_finite() || !end.is_finite() || end <= start {
        return;
    }
    let first = start - 0.5;
    let last = end - 0.5;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mut x0 = first.ceil() as i64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mut x1 = last.floor() as i64;
    let width = i64::try_from(mapper.width).unwrap_or(i64::MAX);
    x0 = x0.max(0);
    x1 = x1.min(width - 1);
    if x0 > x1 {
        return;
    }
    let row_offset = row * mapper.width;
    for x in x0..=x1 {
        if let Ok(column) = usize::try_from(x) {
            let index = (row_offset + column) * 4;
            if let Some(pixel) = rgba.get_mut(index..index + 4) {
                blend(pixel, source);
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn stroke_polylines(
    rgba: &mut [u8],
    mapper: &Mapper,
    polylines: &[Vec<Point>],
    color: [f32; 3],
    alpha: f32,
    line_width: f64,
) {
    let radius = (line_width * mapper.scale * 0.5).max(0.5);
    let source = color_to_rgba(color, alpha);
    let width_f = mapper.width as f64;
    let height_f = mapper.height as f64;
    for polyline in polylines {
        for pair in polyline.windows(2) {
            let (Some(&a), Some(&b)) = (pair.first(), pair.get(1)) else {
                continue;
            };
            if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
                continue;
            }
            let min_x = (a.x.min(b.x) - radius - 1.0).floor();
            let max_x = (a.x.max(b.x) + radius + 1.0).ceil();
            let min_y = (a.y.min(b.y) - radius - 1.0).floor();
            let max_y = (a.y.max(b.y) + radius + 1.0).ceil();
            if max_x < 0.0 || max_y < 0.0 || min_x >= width_f || min_y >= height_f {
                continue;
            }
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let start_x = min_x.max(0.0) as usize;
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let end_x = (max_x.ceil() as usize).min(mapper.width);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let start_y = min_y.max(0.0) as usize;
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let end_y = (max_y.ceil() as usize).min(mapper.height);
            let radius_squared = radius * radius;
            for y in start_y..end_y {
                let py = y as f64 + 0.5;
                for x in start_x..end_x {
                    let px = x as f64 + 0.5;
                    if point_segment_distance(px, py, a, b) <= radius_squared {
                        let index = (y * mapper.width + x) * 4;
                        if let Some(pixel) = rgba.get_mut(index..index + 4) {
                            blend(pixel, source);
                        }
                    }
                }
            }
        }
    }
}

fn point_segment_distance(px: f64, py: f64, a: Point, b: Point) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared <= f64::EPSILON {
        0.0
    } else {
        (((px - a.x) * dx + (py - a.y) * dy) / length_squared).clamp(0.0, 1.0)
    };
    let closest_x = a.x + t * dx;
    let closest_y = a.y + t * dy;
    let ex = px - closest_x;
    let ey = py - closest_y;
    ex * ex + ey * ey
}

fn color_to_rgba(color: [f32; 3], alpha: f32) -> [u8; 4] {
    let channel = |value: f32| -> u8 {
        let scaled = f64::from(value.clamp(0.0, 1.0)) * 255.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rounded = scaled.round() as u8;
        rounded
    };
    let alpha_byte = channel(alpha);
    [
        channel(color[0]),
        channel(color[1]),
        channel(color[2]),
        alpha_byte,
    ]
}

fn blend(pixel: &mut [u8], source: [u8; 4]) {
    let alpha = u32::from(source[3]);
    if alpha == 0 {
        return;
    }
    if alpha == 255 {
        pixel[0] = source[0];
        pixel[1] = source[1];
        pixel[2] = source[2];
        pixel[3] = 255;
        return;
    }
    let inverse = 255 - alpha;
    for (channel, &source_value) in pixel.iter_mut().zip(source.iter()).take(3) {
        let blended = (u32::from(source_value) * alpha + u32::from(*channel) * inverse + 127) / 255;
        *channel = u8::try_from(blended).unwrap_or(255);
    }
    pixel[3] = 255;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::extract_text;

    fn build_pdf(objects: &[Vec<u8>], root: u32) -> Vec<u8> {
        let mut file = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(file.len());
            file.extend_from_slice((index + 1).to_string().as_bytes());
            file.extend_from_slice(b" 0 obj\n");
            file.extend_from_slice(object);
            file.extend_from_slice(b"\nendobj\n");
        }
        let xref_at = file.len();
        let size = objects.len() + 1;
        file.extend_from_slice(b"xref\n0 ");
        file.extend_from_slice(size.to_string().as_bytes());
        file.extend_from_slice(b"\n0000000000 65535 f \n");
        for offset in offsets {
            file.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        file.extend_from_slice(b"trailer\n<< /Size ");
        file.extend_from_slice(size.to_string().as_bytes());
        file.extend_from_slice(b" /Root ");
        file.extend_from_slice(root.to_string().as_bytes());
        file.extend_from_slice(b" 0 R >>\nstartxref\n");
        file.extend_from_slice(xref_at.to_string().as_bytes());
        file.extend_from_slice(b"\n%%EOF\n");
        file
    }

    fn simple_document(content: &[u8], media_box: &str) -> Vec<u8> {
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"\nendstream");
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox {media_box} /Contents 4 0 R /Resources << >> >>"
        )
        .into_bytes();
        build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                page,
                stream,
            ],
            1,
        )
    }

    #[test]
    fn builds_display_list_with_paths_colors_and_text() -> Result<(), PdfError> {
        let content = b"q 1 0 0 rg 0.5 0.25 0.5 0.5 re f Q\n\
                        BT /F1 12 Tf 10 20 Td (Hi) Tj ET\n\
                        BT /F2 10 Tf 1 0 0 1 30 40 Tm [(A) -100 (B)] TJ ET\n\
                        0 0 1 RG 2 w 0 0 m 100 100 l S\n";
        let pdf = simple_document(content, "[0 0 200 200]");
        assert_eq!(page_count(&pdf)?, 1);
        let display = page_display_list(&pdf, 0)?;
        assert_eq!((display.width, display.height), (200.0, 200.0));
        assert_eq!(display.rotation, 0);
        assert_eq!(display.operations.len(), 2);
        match display.operations.first() {
            Some(DrawOp::FillPath {
                color, even_odd, ..
            }) => {
                assert_eq!(*color, [1.0, 0.0, 0.0]);
                assert!(!*even_odd);
            }
            _ => return Err(PdfError::Invalid("expected fill")),
        }
        match display.operations.get(1) {
            Some(DrawOp::StrokePath { color, width, .. }) => {
                assert_eq!(*color, [0.0, 0.0, 1.0]);
                assert_eq!(*width, 2.0);
            }
            _ => return Err(PdfError::Invalid("expected stroke")),
        }
        assert_eq!(display.text_runs.len(), 3);
        let first = display.text_runs.first().ok_or(PdfError::Invalid("text"))?;
        assert_eq!(first.text, "Hi");
        assert_eq!(first.font, "F1");
        assert_eq!(first.font_size, 12.0);
        assert!((first.x - 10.0).abs() < 1e-6);
        assert!((first.y - 20.0).abs() < 1e-6);
        assert_eq!(
            display
                .text_runs
                .iter()
                .skip(1)
                .map(|run| run.text.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B"]
        );
        assert_eq!(extract_text(&pdf)?, "HiAB");
        Ok(())
    }

    #[test]
    fn rasterizes_filled_rectangles_with_transforms_and_crop() -> Result<(), PdfError> {
        let content = b"1 0 0 rg 0 0 100 100 re f 0 1 0 rg q 2 0 0 2 50 0 cm 0 0 25 25 re f Q";
        let pdf = simple_document(content, "[0 0 100 100]");
        let raster = render_page(&pdf, 0, 1.0)?;
        assert_eq!((raster.width(), raster.height()), (100, 100));
        // PDF y is bottom-up; raster y is top-down.
        assert_eq!(raster.pixel(10, 10), Some([255, 0, 0, 255]));
        assert_eq!(raster.pixel(20, 95), Some([255, 0, 0, 255]));
        // Green rectangle occupies user x 50..100, y 0..50 -> raster x 50..100, y 50..100.
        assert_eq!(raster.pixel(60, 90), Some([0, 255, 0, 255]));
        assert_eq!(raster.pixel(10, 90), Some([255, 0, 0, 255]));
        Ok(())
    }

    #[test]
    fn rotates_and_scales_page_coordinates() -> Result<(), PdfError> {
        let content = b"1 0 0 rg 0 0 20 10 re f";
        let page = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] /CropBox [0 0 100 50] /Rotate 90 /Contents 4 0 R /Resources << >> >>".to_vec();
        let mut stream_obj = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream_obj.extend_from_slice(content);
        stream_obj.extend_from_slice(b"\nendstream");
        let pdf = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                page,
                stream_obj,
            ],
            1,
        );
        let display = page_display_list(&pdf, 0)?;
        assert_eq!(display.rotation, 90);
        assert_eq!((display.width, display.height), (50.0, 100.0));
        let raster = render_page(&pdf, 0, 1.0)?;
        assert_eq!((raster.width(), raster.height()), (50, 100));
        // Under 90-degree clockwise rotation, user (0..20,0..10) maps to
        // raster x 0..10, y 0..20.
        assert_eq!(raster.pixel(5, 10), Some([255, 0, 0, 255]));
        assert_eq!(raster.pixel(30, 70), Some([255, 255, 255, 255]));
        Ok(())
    }

    #[test]
    fn renders_form_xobject_with_translation_and_even_odd_fill() -> Result<(), PdfError> {
        let page_content =
            b"q 1 0 0 1 10 10 cm /Fm1 Do Q 1 0 0 rg 40 40 40 40 re 50 50 20 20 re f*";
        let form_content = b"1 0 0 rg 0 0 20 20 re f";
        let mut form_stream = format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >> /Length {} >>\nstream\n", form_content.len()).into_bytes();
        form_stream.extend_from_slice(form_content);
        form_stream.extend_from_slice(b"\nendstream");
        let mut page_stream =
            format!("<< /Length {} >>\nstream\n", page_content.len()).into_bytes();
        page_stream.extend_from_slice(page_content);
        page_stream.extend_from_slice(b"\nendstream");
        let pdf = build_pdf(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /XObject << /Fm1 5 0 R >> >> >>".to_vec(),
                page_stream,
                form_stream,
            ],
            1,
        );
        let display = page_display_list(&pdf, 0)?;
        assert_eq!(display.operations.len(), 2);
        assert_eq!(display.images_skipped, 0);
        let raster = render_page(&pdf, 0, 1.0)?;
        // Form rectangle at user (10..30,10..30) -> raster x 10..30, y 70..90.
        assert_eq!(raster.pixel(20, 80), Some([255, 0, 0, 255]));
        assert_eq!(raster.pixel(5, 80), Some([255, 255, 255, 255]));
        // Even-odd square with a hole: border red, center white.
        assert_eq!(raster.pixel(45, 55), Some([255, 0, 0, 255]));
        assert_eq!(raster.pixel(60, 45), Some([255, 255, 255, 255]));
        Ok(())
    }

    #[test]
    fn strokes_polylines_and_honors_defaults() -> Result<(), PdfError> {
        let content = b"0 0 1 RG 4 w 10 50 m 90 50 l S";
        let pdf = simple_document(content, "[0 0 100 100]");
        let raster = render_page(&pdf, 0, 1.0)?;
        assert_eq!(raster.pixel(50, 50), Some([0, 0, 255, 255]));
        assert_eq!(raster.pixel(50, 51), Some([0, 0, 255, 255]));
        assert_eq!(raster.pixel(50, 53), Some([255, 255, 255, 255]));
        assert_eq!(raster.pixel(50, 40), Some([255, 255, 255, 255]));
        assert_eq!(raster.pixel(5, 50), Some([255, 255, 255, 255]));
        assert_eq!(render_page(&pdf, 0, 0.0), Err(PdfError::Invalid("scale")));
        assert_eq!(
            page_display_list(&pdf, 5),
            Err(PdfError::Invalid("page index"))
        );
        Ok(())
    }
}
