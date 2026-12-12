//! The overlay windows (spike S6): click-through, never activated, drawn
//! only by the compositor. Each shows the host backdrop (the desktop behind
//! it, blurred by the system) through our own effects: extra Gaussian blur
//! and saturation. A tint layer goes on top, and the texture (grain, frost,
//! mist) on top of that. All go through two masks: a linear gradient that
//! limits them to a band along one edge when the gradient is on, and the
//! holes for windows under the overlay that stay sharp (app-wide focus,
//! app groups, pinned windows). Each display has two, which crossfade when the window to
//! keep sharp changes (`focal_core::fade`).

use std::cell::Cell;

use focal_core::color::{Rgb, TintColor};
use focal_core::plan::{GradientParams, MAX_RADIUS, MIN_RADIUS};
use focal_core::settings::{Edge, Texture};
use focal_core::plan::MaskStep;
use focal_core::{EffectParams, Fader};
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffectSource};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBrush, CompositionColorBrush, CompositionColorGradientStop, CompositionEffectBrush, CompositionEffectSourceParameter,
    CompositionLinearGradientBrush, CompositionMappingMode, CompositionMaskBrush, CompositionRadialGradientBrush, CompositionStretch, Compositor,
    ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{COLORREF, E_ACCESSDENIED, ERROR_INVALID_WINDOW_HANDLE, HINSTANCE, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};
use windows_numerics::Vector2;

use crate::displays::Screen;
use crate::effect::{ALPHA_MASK, COLOR_MATRIX, Effect, GAUSSIAN_BLUR, Prop, SATURATION, Value};
use crate::{texture, windowlist};

/// The host backdrop comes already blurred by the system (spike S6), so
/// our own blur can only add to it. To get near the Mac's "0 is sharp",
/// the blur slider is split at this level (0–100):
/// - below it, the blurred backdrop fades in over the sharp screen, from
///   none at 0 to all of it here (a blend, not a lighter blur);
/// - above it, our Gaussian blur adds up to `MAX_EXTRA_STDDEV` on top.
///
/// 35 was picked by eye against 60 (about where the system blur matches
/// the Mac's radius): it keeps the blended range short (2026-12-07).
const BLUR_FLOOR: f64 = 35.0;
/// Direct2D standard deviation of our own blur at blur 100.
const MAX_EXTRA_STDDEV: f64 = 40.0;

thread_local! {
    /// A guest lock is on (ADR-038): the overlays take clicks.
    static LOCKED: Cell<bool> = const { Cell::new(false) };
}

/// Whether a guest lock is on, for the overlays' window procedure.
pub fn locked() -> bool {
    LOCKED.get()
}

/// Guest Lock (ADR-038): during a lock the overlays take every click (and
/// each asks for the owner) instead of letting it through. A layered
/// window with `WS_EX_TRANSPARENT` passes clicks on whatever its hit test
/// says, so the style goes for the lock and comes back after it. Called
/// again after the overlays are rebuilt.
pub fn set_locked(overlays: &[DisplayOverlays], on: bool) {
    LOCKED.set(on);
    for hwnd in overlays.iter().flat_map(DisplayOverlays::hwnds) {
        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let ex = if on { ex & !WS_EX_TRANSPARENT.0 } else { ex | WS_EX_TRANSPARENT.0 };
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex as i32);
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        }
    }
}

/// The core's blur radius as the slider level, 0–100.
fn slider_level(radius: f64) -> f64 {
    let t = ((radius - MIN_RADIUS) / (MAX_RADIUS - MIN_RADIUS)).clamp(0.0, 1.0);
    t.sqrt() * 100.0
}

/// For a blur radius: how much of the blurred backdrop shows (0–1), and
/// our extra blur on top of it.
fn backdrop_and_blur(radius: f64) -> (f64, f64) {
    let level = slider_level(radius);
    if level <= BLUR_FLOOR {
        (level / BLUR_FLOOR, 0.0)
    } else {
        (1.0, (level - BLUR_FLOOR) / (100.0 - BLUR_FLOOR) * MAX_EXTRA_STDDEV)
    }
}

pub const CLASS: PCWSTR = w!("FocalOverlay");

/// `image` with the holes cut out (`holed`), or as it is. The holes come
/// in as the source "holes": the hole picture, alpha from its red.
///
/// Holes are cut inside each layer's effect graph: a mask brush inside
/// another, or an effect brush as a mask, draws nothing.
fn cut(image: IGraphicsEffectSource, holed: bool) -> Result<IGraphicsEffect> {
    if !holed {
        return image.cast();
    }
    let picture: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&HSTRING::from("holes"))?.cast()?;
    // White shows the layer, black clears it.
    #[rustfmt::skip]
    let matrix = [
        1.0, 0.0, 0.0, 1.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
    ];
    let alpha = Effect::create(
        "HoleAlpha",
        COLOR_MATRIX,
        vec![
            Prop { name: "ColorMatrix", value: Value::Matrix(matrix) },
            // D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED.
            Prop { name: "AlphaMode", value: Value::U32(1) },
            Prop { name: "ClampOutput", value: Value::Bool(true) },
        ],
        vec![picture],
    );
    Ok(Effect::create("Cut", ALPHA_MASK, vec![], vec![image, alpha.cast()?]))
}

/// The backdrop's effect graph: host backdrop → extra blur → saturation,
/// both animatable so changes need no rebuild.
fn effect_brush(c: &Compositor, holed: bool) -> Result<CompositionEffectBrush> {
    let source: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&HSTRING::from("backdrop"))?.cast()?;
    let blur = Effect::create(
        "Blur",
        GAUSSIAN_BLUR,
        vec![
            Prop { name: "BlurAmount", value: Value::F32(0.0) },
            // Speed over quality, and a hard border: no dark rim at the edges.
            Prop { name: "Optimization", value: Value::U32(1) },
            Prop { name: "BorderMode", value: Value::U32(1) },
        ],
        vec![source],
    );
    let saturation = Effect::create("Saturation", SATURATION, vec![Prop { name: "Saturation", value: Value::F32(1.0) }], vec![blur.cast()?]);
    let animatable: windows_collections::IIterable<HSTRING> =
        vec![HSTRING::from("Blur.BlurAmount"), HSTRING::from("Saturation.Saturation")].into();
    c.CreateEffectFactoryWithProperties(&cut(saturation.cast()?, holed)?, &animatable)?.CreateBrush()
}

/// The tint (source "tint", a colour brush), for the holed layer.
fn tint_brush(c: &Compositor, holed: bool) -> Result<CompositionEffectBrush> {
    let tint: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&HSTRING::from("tint"))?.cast()?;
    c.CreateEffectFactory(&cut(tint, holed)?)?.CreateBrush()
}

/// The texture layer's brush: the tile (source "tile") repeated across the
/// whole visual.
fn tiled_brush(c: &Compositor, holed: bool) -> Result<CompositionEffectBrush> {
    let source: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&HSTRING::from("tile"))?.cast()?;
    let wrap = Effect::create(
        "Tile",
        texture::BORDER,
        vec![Prop { name: "EdgeModeX", value: Value::U32(texture::WRAP) }, Prop { name: "EdgeModeY", value: Value::U32(texture::WRAP) }],
        vec![source],
    );
    c.CreateEffectFactory(&cut(wrap.cast()?, holed)?)?.CreateBrush()
}

/// Corner radius of the holes, in DIPs: a Windows 11 window's.
const WINDOW_RADIUS: f32 = 8.0;

/// `source` shown only where `mask` is opaque.
fn masked(c: &Compositor, source: &CompositionBrush, mask: &CompositionBrush) -> Result<CompositionMaskBrush> {
    let brush = c.CreateMaskBrush()?;
    brush.SetSource(source)?;
    brush.SetMask(mask)?;
    Ok(brush)
}

/// How soft the reveal's edge is, in DIPs (as on macOS, in points).
pub const REVEAL_FEATHER: f64 = 160.0;

/// Where a show or hide that grows from the pointer has got to, for one
/// overlay: a circle about the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RevealCircle {
    /// The pointer, in screen pixels.
    pub origin: (f64, f64),
    /// Where the edge is; it softens over `feather` inside this.
    pub radius: f64,
    /// Every point of every display is within this of `origin`.
    pub reach: f64,
    pub feather: f64,
    /// The overlay shows inside the circle (it is turning on), or outside
    /// it (turning off, the clear circle growing).
    pub inside: bool,
}

/// The hole picture: a small visual tree, white where the overlay shows
/// and black in the holes, drawn into a surface (see `cut`). Steps
/// are painted in order with opaque colours, so a window above a hole
/// fills it back in (as the core's mask steps ask). The reveal from the
/// pointer goes on top: a radial gradient, clear where the overlay shows.
struct Holes {
    /// The tree drawn into the surface: a white background first.
    tree: ContainerVisual,
    background: SpriteVisual,
    /// The reveal: hidden unless one is running.
    circle: SpriteVisual,
    ring: CompositionRadialGradientBrush,
    stops: Vec<CompositionColorGradientStop>,
    surface: windows::UI::Composition::CompositionVisualSurface,
    /// The display's top-left, in screen pixels.
    origin: (f64, f64),
    shown: std::cell::RefCell<Vec<MaskStep>>,
}

impl Holes {
    fn new(c: &Compositor, screen: &Screen) -> Result<Self> {
        let r = screen.rect;
        let size = Vector2 { X: (r.right - r.left) as f32, Y: (r.bottom - r.top) as f32 };
        let tree = c.CreateContainerVisual()?;
        tree.SetSize(size)?;
        let background = c.CreateSpriteVisual()?;
        background.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        background.SetBrush(&c.CreateColorBrushWithColor(Color { A: 255, R: 255, G: 255, B: 255 })?)?;
        tree.Children()?.InsertAtBottom(&background)?;
        let ring = c.CreateRadialGradientBrush()?;
        ring.SetMappingMode(CompositionMappingMode::Absolute)?;
        let mut stops = Vec::new();
        for _ in 0..4 {
            let stop = c.CreateColorGradientStop()?;
            ring.ColorStops()?.Append(&stop)?;
            stops.push(stop);
        }
        let circle = c.CreateSpriteVisual()?;
        circle.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        circle.SetBrush(&ring)?;
        circle.SetIsVisible(false)?;
        tree.Children()?.InsertAtTop(&circle)?;
        let surface = c.CreateVisualSurface()?;
        surface.SetSourceVisual(&tree)?;
        surface.SetSourceSize(size)?;
        Ok(Self { tree, background, circle, ring, stops, surface, origin: (f64::from(r.left), f64::from(r.top)), shown: Default::default() })
    }

    /// Show the reveal's circle, or (`None`) hide it.
    fn set_circle(&self, circle: Option<RevealCircle>) -> Result<()> {
        let Some(c) = circle else { return self.circle.SetIsVisible(false) };
        // A circle big enough that the whole display is inside it.
        let big = c.reach + c.feather;
        self.ring.SetEllipseCenter(Vector2 { X: (c.origin.0 - self.origin.0) as f32, Y: (c.origin.1 - self.origin.1) as f32 })?;
        self.ring.SetEllipseRadius(Vector2 { X: big as f32, Y: big as f32 })?;
        let inner = ((c.radius - c.feather).max(0.0) / big).min(1.0);
        let outer = (c.radius.max(0.0) / big).clamp(inner, 1.0);
        // Black clears the overlay: outside the circle while it turns on,
        // inside while it turns off.
        let (a, b) = if c.inside { (0, 255) } else { (255, 0) };
        for (stop, (offset, alpha)) in self.stops.iter().zip([(0.0, a), (inner, a), (outer, b), (1.0, b)]) {
            stop.SetOffset(offset as f32)?;
            stop.SetColor(Color { A: alpha, R: 0, G: 0, B: 0 })?;
        }
        self.circle.SetIsVisible(true)
    }

    /// A brush showing the picture, one per effect that uses it. Stretched
    /// over the overlay, so the holes line up whatever units the overlay's
    /// visuals use.
    fn picture(&self, c: &Compositor) -> Result<windows::UI::Composition::CompositionSurfaceBrush> {
        let brush = c.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        Ok(brush)
    }

    /// Paint `steps`, unless they are what is shown already.
    fn set(&self, c: &Compositor, steps: &[MaskStep], scale: f32) -> Result<()> {
        if self.shown.borrow().as_slice() == steps {
            return Ok(());
        }
        *self.shown.borrow_mut() = steps.to_vec();
        let children = self.tree.Children()?;
        children.RemoveAll()?;
        children.InsertAtBottom(&self.background)?;
        let white = c.CreateColorBrushWithColor(Color { A: 255, R: 255, G: 255, B: 255 })?;
        let black = c.CreateColorBrushWithColor(Color { A: 255, R: 0, G: 0, B: 0 })?;
        for step in steps {
            let f = step.frame;
            let (w, h) = (f.w as f32, f.h as f32);
            let shape = c.CreateSpriteVisual()?;
            shape.SetOffset(windows_numerics::Vector3 { X: (f.x - self.origin.0) as f32, Y: (f.y - self.origin.1) as f32, Z: 0.0 })?;
            shape.SetSize(Vector2 { X: w, Y: h })?;
            shape.SetBrush(if step.clear { &black } else { &white })?;
            let r = (WINDOW_RADIUS * scale).min(w / 2.0).min(h / 2.0);
            let round = Vector2 { X: r, Y: r };
            shape.SetClip(&c.CreateRectangleClipWithSidesAndRadius(0.0, 0.0, w, h, round, round, round, round)?)?;
            children.InsertAtTop(&shape)?;
        }
        children.InsertAtTop(&self.circle)?;
        Ok(())
    }
}

/// Shape `mask`: opaque all over, or the gradient's band, deepest at its
/// edge (stops from `GradientParams::stops`, shared with macOS).
fn shape_mask(c: &Compositor, mask: &CompositionLinearGradientBrush, gradient: Option<GradientParams>) -> Result<()> {
    let white = |a: f64| Color { A: (a.clamp(0.0, 1.0) * 255.0).round() as u8, R: 255, G: 255, B: 255 };
    let point = |x: f32, y: f32| Vector2 { X: x, Y: y };
    let stops = mask.ColorStops()?;
    stops.Clear()?;
    let (start, end, list) = match gradient {
        None => (point(0.0, 0.0), point(0.0, 1.0), vec![(0.0, 1.0), (1.0, 1.0)]),
        Some(g) => {
            // From the deepest edge across the screen (relative coordinates).
            let (start, end) = match g.edge {
                Edge::Top | Edge::None => (point(0.0, 0.0), point(0.0, 1.0)),
                Edge::Bottom => (point(0.0, 1.0), point(0.0, 0.0)),
                Edge::Left => (point(0.0, 0.0), point(1.0, 0.0)),
                Edge::Right => (point(1.0, 0.0), point(0.0, 0.0)),
            };
            (start, end, g.stops())
        }
    };
    mask.SetStartPoint(start)?;
    mask.SetEndPoint(end)?;
    for (d, a) in list {
        stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(d as f32, white(a))?)?;
    }
    Ok(())
}

/// What `set_effect` last applied, to skip repeats.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    blur: f32,
    /// How much of the blurred backdrop shows.
    backdrop: f32,
    saturation: f32,
    blur_free: bool,
    tint: (u8, u8, u8, u8),
    gradient: Option<GradientParams>,
    texture: Texture,
    texture_alpha: f32,
}

pub enum Placed {
    Already,
    Moved,
    /// Windows refused: the window is elevated (UIPI).
    Denied,
}

pub struct Overlay {
    pub hwnd: HWND,
    compositor: Compositor,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    backdrop: SpriteVisual,
    /// The backdrop's effect, without and (if they could be made) with the
    /// holes.
    effect: Vec<CompositionEffectBrush>,
    /// The tint's colour, likewise.
    tint: Vec<CompositionColorBrush>,
    tint_visual: SpriteVisual,
    /// Where the blur and tint show (the gradient).
    mask: CompositionLinearGradientBrush,
    texture: SpriteVisual,
    tiles: Vec<CompositionEffectBrush>,
    holes: Holes,
    /// Each layer's brush, without and with the holes: backdrop, tint,
    /// texture. The holes cost a surface and more effects, so only an
    /// overlay that has holes uses them.
    brushes: [[CompositionMaskBrush; 2]; 3],
    /// Whether the holed brushes could be made: without them, no holes
    /// and no reveal from the pointer.
    cuts: bool,
    /// What the holes picture has: holes, a reveal.
    has_holes: Cell<bool>,
    revealing: Cell<bool>,
    /// Whether the layers use the holed brushes.
    holed: Cell<bool>,
    look: Cell<Option<Look>>,
    level: Cell<f32>,
    denied: Cell<bool>,
}

impl Overlay {
    pub fn new(c: &Compositor, instance: HINSTANCE, screen: &Screen) -> Result<Self> {
        let r = screen.rect;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("Focal overlay"),
                WS_POPUP,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        // A layered window shows nothing until it has attributes; clicks
        // pass through only when it is layered (spike S6).
        unsafe {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            let on: i32 = 1;
            DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const i32 as *const _, size_of::<i32>() as u32)?;
        }
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let full = Vector2 { X: 1.0, Y: 1.0 };
        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(full)?;
        root.SetOpacity(0.0)?;
        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(full)?;
        let mask = c.CreateLinearGradientBrush()?;
        shape_mask(c, &mask, None)?;
        let gradient: CompositionBrush = mask.cast()?;
        let clear = Color { A: 0, R: 0, G: 0, B: 0 };
        // Without holes: the effect, the tint and the texture, each through
        // the gradient.
        let effect = effect_brush(c, false)?;
        effect.SetSourceParameter(&HSTRING::from("backdrop"), &c.CreateHostBackdropBrush()?)?;
        let tint = c.CreateColorBrushWithColor(clear)?;
        let tiles = tiled_brush(c, false)?;
        let plain = [masked(c, &effect.cast()?, &gradient)?, masked(c, &tint.cast()?, &gradient)?, masked(c, &tiles.cast()?, &gradient)?];
        // With holes: the same, cut inside each effect graph. Each effect
        // gets its own source brushes. If they can't be made, the overlay
        // still blurs, without holes.
        let holes = Holes::new(c, screen)?;
        let holed = (|| -> Result<_> {
            let effect = effect_brush(c, true)?;
            effect.SetSourceParameter(&HSTRING::from("backdrop"), &c.CreateHostBackdropBrush()?)?;
            let tint = c.CreateColorBrushWithColor(clear)?;
            let tint_cut = tint_brush(c, true)?;
            tint_cut.SetSourceParameter(&HSTRING::from("tint"), &tint)?;
            let tiles = tiled_brush(c, true)?;
            for b in [&effect, &tint_cut, &tiles] {
                b.SetSourceParameter(&HSTRING::from("holes"), &holes.picture(c)?)?;
            }
            let brushes = [masked(c, &effect.cast()?, &gradient)?, masked(c, &tint_cut.cast()?, &gradient)?, masked(c, &tiles.cast()?, &gradient)?];
            Ok((effect, tint, tiles, brushes))
        })()
        .inspect_err(|e| log::warn!("windows kept sharp beside the focused one won't show: {e}"))
        .ok();
        let cuts = holed.is_some();
        let (effect, tint, tiles, brushes) = match holed {
            Some((e, t, x, b)) => (vec![effect, e], vec![tint, t], vec![tiles, x], [[plain[0].clone(), b[0].clone()], [plain[1].clone(), b[1].clone()], [plain[2].clone(), b[2].clone()]]),
            None => (vec![effect], vec![tint], vec![tiles], [[plain[0].clone(), plain[0].clone()], [plain[1].clone(), plain[1].clone()], [plain[2].clone(), plain[2].clone()]]),
        };
        backdrop.SetBrush(&brushes[0][0])?;
        let tint_visual = c.CreateSpriteVisual()?;
        tint_visual.SetRelativeSizeAdjustment(full)?;
        tint_visual.SetBrush(&brushes[1][0])?;
        let texture = c.CreateSpriteVisual()?;
        texture.SetRelativeSizeAdjustment(full)?;
        texture.SetIsVisible(false)?;
        texture.SetBrush(&brushes[2][0])?;
        root.Children()?.InsertAtTop(&backdrop)?;
        root.Children()?.InsertAtTop(&tint_visual)?;
        root.Children()?.InsertAtTop(&texture)?;
        target.SetRoot(&root)?;
        Ok(Self {
            hwnd,
            compositor: c.clone(),
            _target: target,
            root,
            backdrop,
            effect,
            tint,
            tint_visual,
            mask,
            texture,
            tiles,
            holes,
            brushes,
            cuts,
            has_holes: Cell::new(false),
            revealing: Cell::new(false),
            holed: Cell::new(false),
            look: Cell::new(None),
            level: Cell::new(0.0),
            denied: Cell::new(false),
        })
    }

    pub fn set_effect(&self, e: &EffectParams, accent: Rgb) {
        let color = match e.tint {
            TintColor::Accent => accent,
            TintColor::Rgb(c) => c,
        };
        let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let (backdrop, blur) = backdrop_and_blur(e.blur_radius);
        let look = Look {
            blur: blur as f32,
            backdrop: backdrop as f32,
            saturation: (1.0 - e.desaturate).clamp(0.0, 1.0) as f32,
            blur_free: e.blur_free,
            tint: (byte(e.tint_alpha), byte(color.r), byte(color.g), byte(color.b)),
            gradient: e.gradient,
            texture: e.texture,
            texture_alpha: e.texture_alpha.clamp(0.0, 1.0) as f32,
        };
        let before = self.look.replace(Some(look));
        if before == Some(look) {
            return;
        }
        if before.map(|b| b.gradient) != Some(look.gradient)
            && let Err(e) = shape_mask(&self.compositor, &self.mask, look.gradient)
        {
            log::warn!("gradient not applied: {e}");
        }
        if before.map(|b| (b.texture, b.texture_alpha)) != Some((look.texture, look.texture_alpha)) {
            self.set_texture(look.texture, look.texture_alpha, before.map(|b| b.texture) != Some(look.texture));
        }
        let applied = (|| -> Result<()> {
            for effect in &self.effect {
                let props = effect.Properties()?;
                props.InsertScalar(&HSTRING::from("Blur.BlurAmount"), look.blur)?;
                props.InsertScalar(&HSTRING::from("Saturation.Saturation"), look.saturation)?;
            }
            // Blur-free: no backdrop, only the tint. (The host backdrop
            // comes blurred, so there is no sharp-but-grey on Windows.)
            self.backdrop.SetIsVisible(!look.blur_free && look.backdrop > 0.0)?;
            self.backdrop.SetOpacity(look.backdrop)?;
            let (a, r, g, b) = look.tint;
            for tint in &self.tint {
                tint.SetColor(Color { A: a, R: r, G: g, B: b })?;
            }
            Ok(())
        })();
        if let Err(e) = applied {
            log::warn!("overlay effect not applied: {e}");
        }
    }

    /// Show texture `t` at `alpha`; `kind_changed`: load its tile.
    fn set_texture(&self, t: Texture, alpha: f32, kind_changed: bool) {
        let applied = (|| -> Result<()> {
            let tile = if t == Texture::None || alpha <= 0.0 { None } else { texture::surface(&self.compositor, t) };
            let Some(tile) = tile else {
                return self.texture.SetIsVisible(false);
            };
            if kind_changed || !self.texture.IsVisible()? {
                let brush = self.compositor.CreateSurfaceBrushWithSurface(&tile)?;
                for tiles in &self.tiles {
                    tiles.SetSourceParameter(&HSTRING::from("tile"), &brush)?;
                }
                // Drawn at `scale`: a visual that much larger (or smaller),
                // scaled back to cover the screen.
                let s = texture::scale(t);
                self.texture.SetRelativeSizeAdjustment(Vector2 { X: 1.0 / s, Y: 1.0 / s })?;
                self.texture.SetScale(windows_numerics::Vector3 { X: s, Y: s, Z: 1.0 })?;
            }
            self.texture.SetOpacity(alpha)?;
            self.texture.SetIsVisible(true)
        })();
        if let Err(e) = applied {
            log::warn!("texture not applied: {e}");
        }
    }

    /// Cut holes for windows under the overlay that stay sharp; no steps,
    /// no holes.
    pub fn set_holes(&self, steps: &[MaskStep]) {
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(self.hwnd) };
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let applied = (|| -> Result<()> {
            self.holes.set(&self.compositor, steps, scale)?;
            self.has_holes.set(!steps.is_empty());
            self.use_holed()
        })();
        if let Err(e) = applied {
            log::warn!("holes not applied: {e}");
        }
    }

    /// Show only part of the overlay, a circle about the pointer, while it
    /// turns on or off (`None`: all of it).
    pub fn set_reveal(&self, circle: Option<RevealCircle>) {
        if circle.is_none() && !self.revealing.get() {
            return;
        }
        let applied = (|| -> Result<()> {
            self.holes.set_circle(circle)?;
            self.revealing.set(circle.is_some());
            self.use_holed()
        })();
        if let Err(e) = applied {
            log::warn!("reveal not drawn: {e}");
        }
    }

    /// Whether this overlay can draw the reveal from the pointer.
    pub fn can_reveal(&self) -> bool {
        self.cuts
    }

    /// Use the holed brushes while the picture has holes or a reveal.
    fn use_holed(&self) -> Result<()> {
        let holed = self.has_holes.get() || self.revealing.get();
        if self.holed.replace(holed) != holed {
            let i = usize::from(holed);
            self.backdrop.SetBrush(&self.brushes[0][i])?;
            self.tint_visual.SetBrush(&self.brushes[1][i])?;
            self.texture.SetBrush(&self.brushes[2][i])?;
        }
        Ok(())
    }

    /// The whole overlay's opacity, 0–1.
    pub fn set_alpha(&self, alpha: f64) {
        let alpha = alpha.clamp(0.0, 1.0) as f32;
        if self.level.get() != alpha {
            self.level.set(alpha);
            let _ = self.root.SetOpacity(alpha);
        }
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) }.as_bool()
    }

    /// Order directly below window `below`, or just above the desktop
    /// when `None`. Showing a hidden window raises it to the top, so it is
    /// shown first and then placed (spike S5). Our windows in `between`
    /// (the app strip) may sit between the two.
    pub fn place(&self, below: Option<u64>, between: &[HWND]) -> Placed {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        if below.is_none() && locked() {
            return self.place_on_top(between);
        }
        let after = match below {
            Some(id) => {
                let target = HWND(id as *mut _);
                if windowlist::elevated(target) {
                    return self.refused(target);
                }
                target
            }
            None => match unsafe { FindWindowW(w!("Progman"), None) } {
                Ok(desktop) => match unsafe { GetWindow(desktop, GW_HWNDPREV) } {
                    Ok(above) if !above.is_invalid() => above,
                    _ => HWND_BOTTOM,
                },
                Err(_) => HWND_BOTTOM,
            },
        };
        unsafe {
            if !self.is_visible() {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            } else if after == self.hwnd || above(self.hwnd, between) == Some(after) {
                return Placed::Already;
            }
            match SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, flags) {
                Ok(()) => {
                    if self.denied.replace(false) {
                        log::info!("blur back: the window in front can be blurred around again");
                    }
                    Placed::Moved
                }
                Err(e) if e.code() == E_ACCESSDENIED => self.refused(after),
                // The window closed since the last look; the next one
                // places the overlay again.
                Err(e) if e.code() == ERROR_INVALID_WINDOW_HANDLE.to_hresult() => {
                    log::debug!("overlay placement skipped: the window closed");
                    Placed::Already
                }
                Err(e) => {
                    log::warn!("overlay placement failed: {e}");
                    Placed::Moved
                }
            }
        }
    }

    /// During a lock with none of the locked windows on screen (minimised,
    /// on another desktop, the time limit ran out): in front of every
    /// ordinary window, so everything is covered. Windows that don't show
    /// (hidden, or on another desktop) are passed over when checking the
    /// order: S12 compared with the raw window above, found a cloaked one
    /// each time, and moved the blur 523 times in a minute.
    fn place_on_top(&self, between: &[HWND]) -> Placed {
        unsafe {
            if !self.is_visible() {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            } else if shown_above(self.hwnd, between).is_none_or(|w| GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0) {
                return Placed::Already;
            }
            match SetWindowPos(self.hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) {
                Ok(()) => Placed::Moved,
                Err(e) => {
                    log::warn!("overlay placement failed: {e}");
                    Placed::Moved
                }
            }
        }
    }

    fn refused(&self, target: HWND) -> Placed {
        self.hide();
        if !self.denied.replace(true) {
            let name = windowlist::exe_name(windowlist::pid_of(target)).unwrap_or_else(|| "it".into());
            log::info!("blur paused: {name} runs as administrator, so Focal can't place the blur behind it");
        }
        Placed::Denied
    }

    pub fn hide(&self) {
        if self.is_visible() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn close(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The nearest window above `hwnd` that shows on this desktop, passing
/// over those in `between`.
fn shown_above(hwnd: HWND, between: &[HWND]) -> Option<HWND> {
    let mut w = hwnd;
    for _ in 0..1024 {
        w = unsafe { GetWindow(w, GW_HWNDPREV) }.ok().filter(|p| !p.is_invalid())?;
        if !between.contains(&w) && unsafe { IsWindowVisible(w) }.as_bool() && !windowlist::cloaked(w) {
            return Some(w);
        }
    }
    None
}

/// The window directly above `hwnd`, passing over those in `between`.
pub fn above(hwnd: HWND, between: &[HWND]) -> Option<HWND> {
    let mut w = hwnd;
    for _ in 0..8 {
        w = unsafe { GetWindow(w, GW_HWNDPREV) }.ok().filter(|p| !p.is_invalid())?;
        if !between.contains(&w) {
            return Some(w);
        }
    }
    None
}

/// A reveal from the pointer, the same for every display: where the
/// pointer was when it started, in screen pixels, how far it is to the
/// farthest display corner, and how soft the edge is (pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sweep {
    pub origin: (f64, f64),
    pub reach: f64,
    pub feather: f64,
}

impl Sweep {
    /// From the pointer at `origin`, on a display at `scale`, across
    /// `screens`.
    pub fn new(origin: (f64, f64), scale: f64, screens: &[Screen]) -> Self {
        let reach = screens
            .iter()
            .flat_map(|s| {
                let r = s.rect;
                [(r.left, r.top), (r.right, r.top), (r.left, r.bottom), (r.right, r.bottom)]
                    .map(|(x, y)| (f64::from(x) - origin.0).hypot(f64::from(y) - origin.1))
            })
            .fold(0.0, f64::max);
        Self { origin, reach, feather: REVEAL_FEATHER * scale }
    }
}

/// A display's two overlay windows and the fades between them.
pub struct DisplayOverlays {
    pub display: u32,
    slots: [Overlay; 2],
    pub fader: Fader,
}

impl DisplayOverlays {
    pub fn new(c: &Compositor, instance: HINSTANCE, screen: &Screen) -> Result<Self> {
        Ok(Self { display: screen.id, slots: [Overlay::new(c, instance, screen)?, Overlay::new(c, instance, screen)?], fader: Fader::new() })
    }

    pub fn hwnds(&self) -> [HWND; 2] {
        [self.slots[0].hwnd, self.slots[1].hwnd]
    }

    /// Draw the fader's state at `now`. `mask`: the holes for the slot
    /// that follows the plan; a slot fading out keeps the holes it had.
    /// `reveal`: the pointer, if showing and hiding grow from it instead
    /// of fading. `reorder`: also put the tracking slot back below its
    /// window if the order changed (after an observation). Returns whether
    /// a window moved.
    /// `between`: our windows that may sit between an overlay and its window.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&self, now: f64, effect: &EffectParams, accent: Rgb, mask: &[MaskStep], reveal: Option<Sweep>, reorder: bool, between: &[HWND]) -> bool {
        let mut moved = false;
        for (o, v) in self.slots.iter().zip(self.fader.view(now)) {
            if v.level <= 0.0 {
                o.hide();
                o.set_reveal(None);
                o.set_alpha(0.0);
                continue;
            }
            o.set_effect(effect, accent);
            if v.tracks {
                o.set_holes(mask);
            }
            // A show or hide on its own sweeps from the pointer; a
            // crossfade between windows always fades. The shape before
            // the alpha: an overlay coming on screen must start empty.
            match reveal.filter(|_| v.alone && v.level < 1.0 && o.can_reveal()) {
                Some(s) => {
                    let span = s.reach + s.feather;
                    let (radius, inside) = if v.rising { (v.level * span, true) } else { ((1.0 - v.level) * span, false) };
                    o.set_reveal(Some(RevealCircle { origin: s.origin, radius, reach: s.reach, feather: s.feather, inside }));
                    o.set_alpha(effect.opacity);
                }
                None => {
                    o.set_reveal(None);
                    o.set_alpha(v.level * effect.opacity);
                }
            }
            if !o.is_visible() || (reorder && v.tracks) {
                moved |= matches!(o.place(v.below, between), Placed::Moved);
            }
        }
        moved
    }

    pub fn close(&self) {
        for o in &self.slots {
            o.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use focal_core::plan::blur_radius;

    #[test]
    fn the_slider_fades_in_then_blurs() {
        assert!((slider_level(blur_radius(42)) - 42.0).abs() < 1e-9);
        let floor = BLUR_FLOOR;
        // 0: sharp. The floor: all of the system blur, nothing added.
        assert_eq!(backdrop_and_blur(blur_radius(0)), (0.0, 0.0));
        let (shown, extra) = backdrop_and_blur(blur_radius(floor as i64));
        assert!(shown > 0.95 && extra < 1.0, "{shown} {extra}");
        // Half-way to the floor: half of the backdrop.
        let (shown, _) = backdrop_and_blur(blur_radius((floor / 2.0) as i64));
        assert!((shown - 0.5).abs() < 0.05, "{shown}");
        assert_eq!(backdrop_and_blur(blur_radius(100)), (1.0, MAX_EXTRA_STDDEV));
    }
}
