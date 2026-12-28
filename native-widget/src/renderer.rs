use std::collections::HashSet;
use std::fs::File;
use std::io::BufWriter;
use std::mem::ManuallyDrop;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1GradientStopCollection, ID2D1LinearGradientBrush,
    ID2D1RadialGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BRUSH_PROPERTIES, D2D1_CAP_STYLE_FLAT,
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_DASH, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_1_0, D2D1_GAMMA_2_2, D2D1_LAYER_OPTIONS_NONE,
    D2D1_LAYER_PARAMETERS, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_LINE_JOIN_BEVEL,
    D2D1_LINE_JOIN_MITER, D2D1_LINE_JOIN_ROUND, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnLoad, WICBitmapLockRead, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::aura::{
    clamp01, lerp, map_perceptual_u_to_arc_u, sample_rounded_rect_perimeter, smoothstep,
    AuraSimState, CrackPolyline, PerimeterSample, Rgb, LIGHTNING_THRESHOLD_TPS,
};
use crate::icons::IconAtlas;
use crate::types::{
    eval_live_session_rate, format_calls_compact, format_cost, format_idle, format_int_commas,
    format_provider_name, format_tokens, format_tps, LiveSession, OpenDropdown, OverviewSnapshot,
    Period, SortMetric, TopModel, UpdateStatus, APP_VERSION, CADENCE_CHOICES, PANEL_H,
    PANEL_RADIUS, PANEL_W, PILL_H, PILL_RADIUS, PILL_W,
};
use crate::win_util::to_wide;

#[derive(Debug, Clone, Copy, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
    pub fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    None,
    DragTitlebar,
    PeriodSelect,
    CadenceSelect,
    RefreshPricing,
    ManualRefresh,
    SortCalls,
    SortTokens,
    SortCost,
    OpenWeb,
    UpdateAction,
    DropdownItem(usize),
    DropdownBody,
    DropdownDismiss,
}

#[derive(Debug, Clone, Default)]
pub struct HitMap {
    pub titlebar: RectF,
    pub period_btn: RectF,
    pub cadence_btn: RectF,
    pub price_btn: RectF,
    pub refresh_btn: RectF,
    pub sort_calls: RectF,
    pub sort_tokens: RectF,
    pub sort_cost: RectF,
    pub open_web_btn: RectF,
    pub update_btn: RectF,
    pub harness_area: RectF,
    pub model_area: RectF,
    pub harness_max_scroll: f32,
    pub model_max_scroll: f32,
    pub dropdown_rect: Option<RectF>,
    pub dropdown_items: Vec<RectF>,
}

impl HitMap {
    pub fn hit_test(&self, x: f32, y: f32) -> HitAction {
        // 打开下拉浮层时优先捕获浮层选项与空白区，防止误点穿透到底层控件
        if let Some(menu_r) = self.dropdown_rect {
            for (idx, item_r) in self.dropdown_items.iter().enumerate() {
                if item_r.contains(x, y) {
                    return HitAction::DropdownItem(idx);
                }
            }
            if menu_r.contains(x, y) {
                return HitAction::DropdownBody;
            }
            if self.period_btn.contains(x, y) {
                return HitAction::PeriodSelect;
            }
            if self.cadence_btn.contains(x, y) {
                return HitAction::CadenceSelect;
            }
            return HitAction::DropdownDismiss;
        }
        if self.period_btn.contains(x, y) {
            return HitAction::PeriodSelect;
        }
        if self.cadence_btn.contains(x, y) {
            return HitAction::CadenceSelect;
        }
        if self.price_btn.contains(x, y) {
            return HitAction::RefreshPricing;
        }
        if self.refresh_btn.contains(x, y) {
            return HitAction::ManualRefresh;
        }
        if self.sort_calls.contains(x, y) {
            return HitAction::SortCalls;
        }
        if self.sort_tokens.contains(x, y) {
            return HitAction::SortTokens;
        }
        if self.sort_cost.contains(x, y) {
            return HitAction::SortCost;
        }
        if self.open_web_btn.contains(x, y) {
            return HitAction::OpenWeb;
        }
        if self.update_btn.contains(x, y) {
            return HitAction::UpdateAction;
        }
        if self.titlebar.contains(x, y) {
            return HitAction::DragTitlebar;
        }
        HitAction::None
    }
}

pub struct RenderInput<'a> {
    pub surface_w: f32,
    pub surface_h: f32,
    pub dpi_scale: f32,
    pub card_x: f32,
    pub card_y: f32,
    pub card_w: f32,
    pub card_h: f32,
    pub card_r: f32,
    pub pill_opacity: f32,
    pub panel_opacity: f32,
    pub now_ms: i64,
    pub period: Period,
    pub cadence_ms: u64,
    pub sort_by: SortMetric,
    pub overview: &'a OverviewSnapshot,
    pub live_sessions: &'a [LiveSession],
    pub active_providers: &'a [String],
    /// 连续 3D 轮播相位（浮点槽位索引，由弹簧物理平滑驱动）
    pub carousel_pos: f32,
    pub effective_tps: f64,
    pub is_demo_speed: bool,
    pub generating_count: usize,
    pub syncing: bool,
    pub loading: bool,
    pub refreshing_pricing: bool,
    pub opening_web: bool,
    pub pricing_notice: Option<&'a str>,
    pub update_status: &'a UpdateStatus,
    pub update_notice: Option<&'a str>,
    pub error_msg: Option<&'a str>,
    pub bumped_models: &'a HashSet<String>,
    pub rank_ups: &'a HashSet<String>,
    pub harness_scroll: f32,
    pub model_scroll: f32,
    pub open_dropdown: OpenDropdown,
    pub hovered_action: HitAction,
    pub aura: &'a AuraSimState,
}

struct TextFormats {
    ui_bold_16: IDWriteTextFormat,
    ui_semi_125: IDWriteTextFormat,
    ui_semi_115: IDWriteTextFormat,
    ui_norm_115: IDWriteTextFormat,
    ui_semi_11: IDWriteTextFormat,
    ui_med_105: IDWriteTextFormat,
    ui_bold_105: IDWriteTextFormat,
    ui_semi_10: IDWriteTextFormat,
    ui_semi_10_lead: IDWriteTextFormat,
    pill_val_95: IDWriteTextFormat,
    pill_val_88: IDWriteTextFormat,
    ui_norm_8: IDWriteTextFormat,
    mono_semi_12: IDWriteTextFormat,
    mono_med_105: IDWriteTextFormat,
    mono_med_10: IDWriteTextFormat,
}

impl TextFormats {
    fn new(dw: &IDWriteFactory) -> windows::core::Result<Self> {
        let mk = |font: &str,
                  weight,
                  size: f32,
                  align: DWRITE_TEXT_ALIGNMENT,
                  ellipsis: bool|
         -> windows::core::Result<IDWriteTextFormat> {
            unsafe {
                let family = to_wide(font);
                let locale = to_wide("zh-CN");
                let fmt = dw.CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    PCWSTR(locale.as_ptr()),
                )?;
                fmt.SetTextAlignment(align)?;
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                if ellipsis {
                    let sign = dw.CreateEllipsisTrimmingSign(&fmt)?;
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    fmt.SetTrimming(&trim, &sign)?;
                }
                Ok(fmt)
            }
        };

        let ui = "Microsoft YaHei UI";
        let num = "Segoe UI";
        let mono = "Consolas";

        Ok(Self {
            ui_bold_16: mk(num, DWRITE_FONT_WEIGHT_BOLD, 16.0, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
            ui_semi_125: mk(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.5, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            ui_semi_115: mk(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5, DWRITE_TEXT_ALIGNMENT_CENTER, true)?,
            ui_norm_115: mk(ui, DWRITE_FONT_WEIGHT_NORMAL, 11.2, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            ui_semi_11: mk(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.0, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            ui_med_105: mk(ui, DWRITE_FONT_WEIGHT_MEDIUM, 10.5, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            ui_bold_105: mk(num, DWRITE_FONT_WEIGHT_BOLD, 10.5, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            ui_semi_10: mk(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.0, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            ui_semi_10_lead: mk(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.0, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
            // 胶囊数字采用紧凑清晰的 Segoe UI，左右留白充裕不撞边
            pill_val_95: mk(num, DWRITE_FONT_WEIGHT_SEMI_BOLD, 9.8, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            pill_val_88: mk(num, DWRITE_FONT_WEIGHT_SEMI_BOLD, 8.8, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            ui_norm_8: mk(ui, DWRITE_FONT_WEIGHT_NORMAL, 8.0, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            mono_semi_12: mk(mono, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            mono_med_105: mk(mono, DWRITE_FONT_WEIGHT_MEDIUM, 10.5, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            mono_med_10: mk(mono, DWRITE_FONT_WEIGHT_MEDIUM, 10.0, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        })
    }
}

struct SurfaceTargets {
    pw: u32,
    ph: u32,
    dpi_scale: f32,
    base_wic: IWICBitmap,
    base_rt: ID2D1RenderTarget,
    glow_wic: IWICBitmap,
    glow_rt: ID2D1RenderTarget,
}

/// 纯原生 Direct2D 软件 WIC 双层合成渲染器（零 GPU 进程，精确还原 Canvas 2D lighter 叠加辉光）
pub struct NativeRenderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    wic: IWICImagingFactory,
    formats: TextFormats,
    stroke_butt_round: ID2D1StrokeStyle,
    stroke_crack_bevel: ID2D1StrokeStyle,
    stroke_round_miter: ID2D1StrokeStyle,
    stroke_dashed: ID2D1StrokeStyle,
    surface: Option<SurfaceTargets>,
    icons: IconAtlas,
    pub hit_map: HitMap,
}

impl NativeRenderer {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let formats = TextFormats::new(&dwrite)?;

            let stroke_butt_round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_FLAT,
                    endCap: D2D1_CAP_STYLE_FLAT,
                    dashCap: D2D1_CAP_STYLE_FLAT,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 4.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            // 裂纹闪电专用：Flat Cap + Bevel Join，整条分支一次 DrawGeometry，零折点亮珠！
            let stroke_crack_bevel = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_FLAT,
                    endCap: D2D1_CAP_STYLE_FLAT,
                    dashCap: D2D1_CAP_STYLE_FLAT,
                    lineJoin: D2D1_LINE_JOIN_BEVEL,
                    miterLimit: 2.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let stroke_round_miter = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_MITER,
                    miterLimit: 4.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let stroke_dashed = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_FLAT,
                    endCap: D2D1_CAP_STYLE_FLAT,
                    dashCap: D2D1_CAP_STYLE_FLAT,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 4.0,
                    dashStyle: D2D1_DASH_STYLE_DASH,
                    dashOffset: 0.0,
                },
                None,
            )?;

            Ok(Self {
                d2d,
                dwrite,
                wic,
                formats,
                stroke_butt_round,
                stroke_crack_bevel,
                stroke_round_miter,
                stroke_dashed,
                surface: None,
                icons: IconAtlas::new(),
                hit_map: HitMap::default(),
            })
        }
    }

    /// DirectWrite 精确文本像素测宽，彻底杜绝字符数估算造成的贴边或大块死空白
    fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if let Ok(layout) = self.dwrite.CreateTextLayout(&wide, fmt, 1000.0, 40.0) {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return metrics.widthIncludingTrailingWhitespace.ceil();
                }
            }
        }
        (text.chars().count() as f32) * 7.0
    }

    fn ensure_surface(&mut self, w: f32, h: f32, dpi_scale: f32) -> windows::core::Result<()> {
        let pw = (w * dpi_scale).round().max(1.0) as u32;
        let ph = (h * dpi_scale).round().max(1.0) as u32;
        let need_rebuild = match &self.surface {
            Some(s) => s.pw != pw || s.ph != ph || (s.dpi_scale - dpi_scale).abs() > 0.01,
            None => true,
        };
        if !need_rebuild {
            return Ok(());
        }
        self.icons.clear();
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * dpi_scale,
            dpiY: 96.0 * dpi_scale,
            ..Default::default()
        };
        unsafe {
            let base_wic = self
                .wic
                .CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let base_rt = self.d2d.CreateWicBitmapRenderTarget(&base_wic, &props)?;
            base_rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            base_rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let glow_wic = self
                .wic
                .CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let glow_rt = self.d2d.CreateWicBitmapRenderTarget(&glow_wic, &props)?;
            glow_rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

            self.surface = Some(SurfaceTargets {
                pw,
                ph,
                dpi_scale,
                base_wic,
                base_rt,
                glow_wic,
                glow_rt,
            });
        }
        Ok(())
    }

    pub fn render_into_bgra(
        &mut self,
        input: &RenderInput<'_>,
        out_bgra: &mut Vec<u8>,
    ) -> windows::core::Result<(u32, u32)> {
        self.ensure_surface(input.surface_w, input.surface_h, input.dpi_scale)?;
        self.hit_map = HitMap::default();

        let surf = self.surface.as_ref().unwrap();
        let base_rt = surf.base_rt.clone();
        let glow_rt = surf.glow_rt.clone();
        let pw = surf.pw;
        let ph = surf.ph;

        let card_rect = RectF {
            x: input.card_x,
            y: input.card_y,
            w: input.card_w,
            h: input.card_h,
        };
        let card_r = input.card_r.min(card_rect.w * 0.5).min(card_rect.h * 0.5);
        let d2d_rr = D2D1_ROUNDED_RECT {
            rect: card_rect.to_d2d(),
            radiusX: card_r,
            radiusY: card_r,
        };
        let clip_geom = unsafe { self.d2d.CreateRoundedRectangleGeometry(&d2d_rr)? };

        let has_glow = input.aura.profile.intensity > 0.005
            || !input.aura.sparks.is_empty()
            || !input.aura.crack_trees.is_empty()
            || input.effective_tps >= 0.5;

        // =====================================================================
        // Pass A: 通透暗色玻璃界面 + 图标 + DirectWrite 排版 + 轻柔底衬
        // =====================================================================
        unsafe {
            base_rt.BeginDraw();
            base_rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));

            let mut layer_params = D2D1_LAYER_PARAMETERS {
                contentBounds: card_rect.to_d2d(),
                geometricMask: ManuallyDrop::new(Some(clip_geom.clone().into())),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            base_rt.PushLayer(&layer_params, None);
            ManuallyDrop::drop(&mut layer_params.geometricMask);

            // 1. 通透暗色磨砂玻璃底色（还原参考图通透蓝黑质感）
            let is_pill_heavy = input.pill_opacity > input.panel_opacity;
            let bg_alpha = if is_pill_heavy { 0.78 } else { 0.76 };
            let bg_brush = solid(&base_rt, 8, 15, 30, bg_alpha)?;
            base_rt.FillRoundedRectangle(&d2d_rr, &bg_brush);

            if let Ok(tl_glow) = radial_brush(
                &base_rt,
                card_rect.x,
                card_rect.y,
                card_rect.w * 1.15,
                card_rect.h * 0.72,
                &[(0.0, rgba(56, 189, 248, 0.16)), (0.58, rgba(56, 189, 248, 0.0))],
            ) {
                base_rt.FillRectangle(&card_rect.to_d2d(), &tl_glow);
            }
            if let Ok(br_glow) = radial_brush(
                &base_rt,
                card_rect.x + card_rect.w,
                card_rect.y + card_rect.h,
                card_rect.w * 1.1,
                card_rect.h * 0.72,
                &[(0.0, rgba(129, 140, 248, 0.14)), (0.58, rgba(129, 140, 248, 0.0))],
            ) {
                base_rt.FillRectangle(&card_rect.to_d2d(), &br_glow);
            }

            // 2. 胶囊层（48x176）
            if input.pill_opacity > 0.02 {
                self.draw_pill_layer(&base_rt, card_rect, input)?;
            }

            // 3. 展开实时面板层（400x600）
            if input.panel_opacity > 0.02 {
                self.draw_panel_layer(&base_rt, card_rect, input)?;
            }

            // 4. 克制的玻璃外收边：有流光活跃时大幅压低静边亮度，杜绝“硬框套金属管”双层硬线伪影
            let [pr, pg, pb] = input.aura.profile.primary_rgb;
            let border_col = if input.effective_tps >= 0.5 {
                rgba(pr, pg, pb, 0.16)
            } else {
                rgba(148, 210, 255, 0.24)
            };
            let border_brush = base_rt.CreateSolidColorBrush(&border_col, None)?;
            let inner_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: card_rect.x + 0.5,
                    top: card_rect.y + 0.5,
                    right: card_rect.x + card_rect.w - 0.5,
                    bottom: card_rect.y + card_rect.h - 0.5,
                },
                radiusX: (card_r - 0.5).max(0.0),
                radiusY: (card_r - 0.5).max(0.0),
            };
            base_rt.DrawRoundedRectangle(&inner_rr, &border_brush, 0.9, None);

            // 5. 最高层级特效 source-over 通道（柔和内向羽化底晕 + 极淡裂纹蚀痕）
            if has_glow {
                self.draw_aura_base_pass(&base_rt, card_rect, card_r, input)?;
            }

            base_rt.PopLayer();
            let _ = base_rt.EndDraw(None, None);
        }

        // =====================================================================
        // Pass B: 最高层级加法辉光通道（绕轮廓流光 + 微电火花 + 500+ 极细裂纹闪电）
        // =====================================================================
        if has_glow {
            unsafe {
                glow_rt.BeginDraw();
                glow_rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                let mut g_params = D2D1_LAYER_PARAMETERS {
                    contentBounds: card_rect.to_d2d(),
                    geometricMask: ManuallyDrop::new(Some(clip_geom.into())),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS_NONE,
                };
                glow_rt.PushLayer(&g_params, None);
                ManuallyDrop::drop(&mut g_params.geometricMask);

                self.draw_aura_additive_pass(&glow_rt, card_rect, card_r, input)?;

                glow_rt.PopLayer();
                let _ = glow_rt.EndDraw(None, None);
            }
        }

        // =====================================================================
        // Pass C: 预乘加法合成到输出 BGRA32 缓冲
        // =====================================================================
        let surf = self.surface.as_ref().unwrap();
        let total_bytes = (pw * ph * 4) as usize;
        out_bgra.resize(total_bytes, 0);

        unsafe {
            let rc = WICRect {
                X: 0,
                Y: 0,
                Width: pw as i32,
                Height: ph as i32,
            };
            let base_lock = surf.base_wic.Lock(&rc, WICBitmapLockRead.0 as u32)?;
            let mut b_len = 0u32;
            let mut b_ptr = std::ptr::null_mut();
            base_lock.GetDataPointer(&mut b_len, &mut b_ptr)?;
            let base_stride = base_lock.GetStride()? as usize;
            let row_bytes = (pw * 4) as usize;
            for y in 0..ph as usize {
                let src = std::slice::from_raw_parts(b_ptr.add(y * base_stride), row_bytes);
                let dst = &mut out_bgra[y * row_bytes..(y + 1) * row_bytes];
                dst.copy_from_slice(src);
            }

            if has_glow {
                let glow_lock = surf.glow_wic.Lock(&rc, WICBitmapLockRead.0 as u32)?;
                let mut g_len = 0u32;
                let mut g_ptr = std::ptr::null_mut();
                glow_lock.GetDataPointer(&mut g_len, &mut g_ptr)?;
                let glow_stride = glow_lock.GetStride()? as usize;
                for y in 0..ph as usize {
                    let g_row = std::slice::from_raw_parts(g_ptr.add(y * glow_stride), row_bytes);
                    let d_row = &mut out_bgra[y * row_bytes..(y + 1) * row_bytes];
                    let mut i = 0;
                    while i < row_bytes {
                        let sb = g_row[i] as u16;
                        let sg = g_row[i + 1] as u16;
                        let sr = g_row[i + 2] as u16;
                        let sa = g_row[i + 3] as u16;
                        if (sb | sg | sr | sa) != 0 {
                            let da = (d_row[i + 3] as u16 + sa).min(255);
                            let db = (d_row[i] as u16 + sb).min(da);
                            let dg = (d_row[i + 1] as u16 + sg).min(da);
                            let dr = (d_row[i + 2] as u16 + sr).min(da);
                            d_row[i] = db as u8;
                            d_row[i + 1] = dg as u8;
                            d_row[i + 2] = dr as u8;
                            d_row[i + 3] = da as u8;
                        }
                        i += 4;
                    }
                }
            }
        }

        Ok((pw, ph))
    }

    fn draw_pill_layer(
        &mut self,
        rt: &ID2D1RenderTarget,
        card: RectF,
        input: &RenderInput<'_>,
    ) -> windows::core::Result<()> {
        let op = input.pill_opacity;
        let cx = card.x + card.w * 0.5;
        // 平衡的垂直节奏：能量球 y=22, 图标舞台 y=52, 三组指标 y=77/107/137（上下呼吸感对称）
        let orb_cy = card.y + 22.0;
        let is_active = input.generating_count > 0 || input.effective_tps >= 0.5;
        let is_lightning = input.effective_tps >= LIGHTNING_THRESHOLD_TPS;

        unsafe {
            // 1. 顶部柔光能量球（直径 ~19px，低饱和通透玻璃融合，彻底消除白斑过曝与塑料气泡感）
            let [pr, pg, pb] = input.aura.profile.primary_rgb;
            let [sr, sg, sb] = input.aura.profile.secondary_rgb;
            let pulse = if is_active {
                let freq = 0.0032 + input.aura.profile.intensity * 0.0035;
                0.90 + 0.10 * ((input.now_ms as f32) * freq).sin()
            } else {
                1.0
            };
            let orb_r = 9.5 * (0.95 + 0.05 * pulse);

            let halo_col = if is_lightning {
                rgba(103, 232, 249, 0.34 * op)
            } else if is_active {
                rgba(pr, pg, pb, 0.32 * op)
            } else {
                rgba(45, 212, 191, 0.24 * op)
            };
            if let Ok(halo) = radial_brush_gamma(
                rt,
                cx,
                orb_cy,
                16.0,
                16.0,
                &[(0.0, halo_col), (1.0, rgba(0, 0, 0, 0.0))],
                D2D1_GAMMA_1_0,
            ) {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: orb_cy },
                        radiusX: 16.0,
                        radiusY: 16.0,
                    },
                    &halo,
                );
            }

            // 线性 gamma 柔和径向渐变，消除过曝死白点，呈现通透磨砂宝石球质感
            let orb_stops: [(f32, D2D1_COLOR_F); 3] = if is_lightning {
                [
                    (0.0, rgba(215, 248, 255, 0.88 * op)),
                    (0.55, rgba(56, 189, 248, 0.80 * op)),
                    (1.0, rgba(234, 179, 8, 0.68 * op)),
                ]
            } else if is_active {
                [
                    (0.0, rgba(186, 238, 252, 0.86 * op)),
                    (0.58, rgba(pr, pg, pb, 0.78 * op)),
                    (1.0, rgba(sr, sg, sb, 0.72 * op)),
                ]
            } else {
                [
                    (0.0, rgba(110, 231, 183, 0.82 * op)),
                    (0.58, rgba(20, 184, 166, 0.78 * op)),
                    (1.0, rgba(14, 116, 144, 0.82 * op)),
                ]
            };
            if let Ok(orb_brush) = radial_brush_gamma(
                rt,
                cx - 2.0,
                orb_cy - 2.4,
                orb_r * 1.85,
                orb_r * 1.85,
                &orb_stops,
                D2D1_GAMMA_1_0,
            ) {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: orb_cy },
                        radiusX: orb_r,
                        radiusY: orb_r,
                    },
                    &orb_brush,
                );
            }
            // 极淡内轮廓让宝石球融入暗色玻璃
            let orb_rim = solid(rt, 255, 255, 255, 0.22 * op)?;
            rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: orb_cy },
                    radiusX: orb_r - 0.35,
                    radiusY: orb_r - 0.35,
                },
                &orb_rim,
                0.7,
                None,
            );

            let icon_stroke = solid(rt, 8, 30, 38, 0.82 * op)?;
            if is_active {
                self.draw_lightning_glyph(rt, cx, orb_cy, 10.2, &icon_stroke, 1.4)?;
            } else {
                self.draw_check_glyph(rt, cx, orb_cy, 9.8, &icon_stroke, 1.55)?;
            }
            // 有可用更新时，在胶囊顶部能量球右上方点亮醒目的翡翠绿角标点
            if matches!(input.update_status, UpdateStatus::Available { .. }) {
                let badge_ring = solid(rt, 8, 15, 30, 0.92 * op)?;
                let badge_dot = solid(rt, 52, 211, 153, op)?;
                let bx = cx + 8.5;
                let by = orb_cy - 8.0;
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: bx, y: by },
                        radiusX: 4.3,
                        radiusY: 4.3,
                    },
                    &badge_ring,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: bx, y: by },
                        radiusX: 3.1,
                        radiusY: 3.1,
                    },
                    &badge_dot,
                );
            }

            // 2. Harness 图标 3D 环绕轮播舞台（y=52，卡片始终正对用户：近大远小等比缩放 + 低层级压暗 + 前景玻璃高光）
            let stage_cy = card.y + 52.0;
            if input.active_providers.is_empty() {
                let muted = solid(rt, 165, 184, 212, 0.72 * op)?;
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: stage_cy },
                        radiusX: 8.0,
                        radiusY: 8.0,
                    },
                    &muted,
                    1.4,
                    None,
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: cx, y: stage_cy - 4.0 },
                    D2D_POINT_2F { x: cx, y: stage_cy },
                    &muted,
                    1.4,
                    Some(&self.stroke_round_miter),
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: cx, y: stage_cy },
                    D2D_POINT_2F { x: cx + 3.0, y: stage_cy + 1.8 },
                    &muted,
                    1.4,
                    Some(&self.stroke_round_miter),
                );
            } else {
                let total = input.active_providers.len();

                // 计算全部活跃 Harness 的 3D 环绕投影槽位，并按 depth 由远到近排序（画家算法）
                let mut slots: Vec<(usize, CarouselSlot3D)> = (0..total)
                    .map(|idx| (idx, compute_carousel_3d_slot(idx, input.carousel_pos, total)))
                    .collect();
                slots.sort_by(|a, b| a.1.depth.total_cmp(&b.1.depth));

                let mut prev_xform = Matrix3x2::identity();
                rt.GetTransform(&mut prev_xform);

                let half = 10.5_f32;
                let local_rect = RectF { x: -half, y: -half, w: 21.0, h: 21.0 };
                let local_bounds = D2D_RECT_F {
                    left: -half - 1.0,
                    top: -half - 1.0,
                    right: half + 1.0,
                    bottom: half + 1.0,
                };
                let local_rr = D2D1_ROUNDED_RECT {
                    rect: local_rect.to_d2d(),
                    radiusX: 5.5,
                    radiusY: 5.5,
                };

                for (idx, slot) in slots {
                    if slot.alpha * op <= 0.02 {
                        continue;
                    }
                    let provider = &input.active_providers[idx];
                    let local_xform = Matrix3x2 {
                        M11: slot.scale,
                        M12: 0.0,
                        M21: 0.0,
                        M22: slot.scale,
                        M31: cx + slot.dx,
                        M32: stage_cy + slot.dy,
                    };
                    let combined = local_xform * prev_xform;
                    rt.SetTransform(&combined);

                    let draw_res: windows::core::Result<()> = (|| {
                        if let Some(bmp) = self.icons.get_or_load(provider, &self.wic, rt) {
                            if let Ok(mask) = self.d2d.CreateRoundedRectangleGeometry(&local_rr) {
                                let mut lp = D2D1_LAYER_PARAMETERS {
                                    contentBounds: local_bounds,
                                    geometricMask: ManuallyDrop::new(Some(mask.into())),
                                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                                    maskTransform: Matrix3x2::identity(),
                                    opacity: slot.alpha * op,
                                    opacityBrush: ManuallyDrop::new(None),
                                    layerOptions: D2D1_LAYER_OPTIONS_NONE,
                                };
                                rt.PushLayer(&lp, None);
                                ManuallyDrop::drop(&mut lp.geometricMask);
                                rt.DrawBitmap(
                                    bmp,
                                    Some(&local_rect.to_d2d()),
                                    1.0,
                                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                    None,
                                );
                                // 3D 圆柱背光暗面遮罩：越靠侧/后方越压暗，滚回正前自然提亮
                                if slot.shade > 0.01 {
                                    let shade_b = solid(rt, 4, 9, 20, slot.shade)?;
                                    rt.FillRectangle(&local_rect.to_d2d(), &shade_b);
                                }
                                rt.PopLayer();
                            }
                        } else {
                            let chip_bg = solid(rt, 18, 36, 66, 0.92 * slot.alpha * op)?;
                            rt.FillRoundedRectangle(&local_rr, &chip_bg);
                            let txt_b = solid(rt, 186, 230, 253, slot.alpha * op)?;
                            let abbr: String = format_provider_name(provider)
                                .chars()
                                .take(2)
                                .collect::<String>()
                                .to_uppercase();
                            draw_text(rt, &abbr, &self.formats.pill_val_95, local_rect, &txt_b);
                            if slot.shade > 0.01 {
                                let shade_b = solid(rt, 4, 9, 20, slot.shade * slot.alpha * op)?;
                                rt.FillRoundedRectangle(&local_rr, &shade_b);
                            }
                        }

                        // 正前方微弱玻璃高光描边，突出聚焦层级
                        if slot.rim_alpha > 0.01 {
                            let rim_b = solid(rt, 224, 242, 254, slot.rim_alpha * op)?;
                            rt.DrawRoundedRectangle(&local_rr, &rim_b, 0.75, None);
                        }
                        Ok(())
                    })();

                    rt.SetTransform(&prev_xform);
                    draw_res?;
                }
            }

            // 3. 三组竖向紧凑数字指标（Segoe UI 窄字形 + 超长自动缩字号，两侧充裕留白）
            let val_brush = solid(rt, 248, 250, 252, 0.96 * op)?;
            let sub_brush = solid(rt, 186, 204, 230, 0.78 * op)?;

            let pick_num_fmt = |s: &str| -> &IDWriteTextFormat {
                if s.len() >= 7 {
                    &self.formats.pill_val_88
                } else {
                    &self.formats.pill_val_95
                }
            };

            let row1_y = card.y + 77.0;
            let cost_s = format_cost(input.overview.cost);
            draw_text(
                rt,
                &cost_s,
                pick_num_fmt(&cost_s),
                RectF { x: card.x + 2.0, y: row1_y, w: card.w - 4.0, h: 13.0 },
                &val_brush,
            );
            draw_text(
                rt,
                "今日",
                &self.formats.ui_norm_8,
                RectF { x: card.x + 2.0, y: row1_y + 12.0, w: card.w - 4.0, h: 11.0 },
                &sub_brush,
            );

            let row2_y = card.y + 107.0;
            let tok_s = format_tokens(input.overview.total_tokens());
            draw_text(
                rt,
                &tok_s,
                pick_num_fmt(&tok_s),
                RectF { x: card.x + 2.0, y: row2_y, w: card.w - 4.0, h: 13.0 },
                &val_brush,
            );
            draw_text(
                rt,
                "Tok",
                &self.formats.ui_norm_8,
                RectF { x: card.x + 2.0, y: row2_y + 12.0, w: card.w - 4.0, h: 11.0 },
                &sub_brush,
            );

            let row3_y = card.y + 137.0;
            if input.effective_tps >= 0.5 {
                let speed_brush = if is_lightning {
                    solid(rt, 254, 240, 138, op)?
                } else {
                    solid(rt, pr.max(125), pg.max(200), pb.max(245), op)?
                };
                let speed_sub_brush = solid(rt, 186, 230, 253, 0.88 * op)?;
                let spd_s = format_tps(input.effective_tps);
                draw_text(
                    rt,
                    &spd_s,
                    &self.formats.ui_bold_105,
                    RectF { x: card.x + 2.0, y: row3_y, w: card.w - 4.0, h: 13.0 },
                    &speed_brush,
                );
                draw_text(
                    rt,
                    if input.is_demo_speed { "演示" } else { "tok/s" },
                    &self.formats.ui_norm_8,
                    RectF { x: card.x + 2.0, y: row3_y + 12.0, w: card.w - 4.0, h: 11.0 },
                    &speed_sub_brush,
                );
            } else {
                let calls_s = format_calls_compact(input.overview.calls);
                draw_text(
                    rt,
                    &calls_s,
                    pick_num_fmt(&calls_s),
                    RectF { x: card.x + 2.0, y: row3_y, w: card.w - 4.0, h: 13.0 },
                    &val_brush,
                );
                draw_text(
                    rt,
                    "请求",
                    &self.formats.ui_norm_8,
                    RectF { x: card.x + 2.0, y: row3_y + 12.0, w: card.w - 4.0, h: 11.0 },
                    &sub_brush,
                );
            }
        }

        Ok(())
    }

    fn draw_panel_layer(
        &mut self,
        rt: &ID2D1RenderTarget,
        card: RectF,
        input: &RenderInput<'_>,
    ) -> windows::core::Result<()> {
        if card.w < 220.0 {
            return Ok(());
        }
        let op = input.panel_opacity;
        let x0 = card.x;
        let y0 = card.y;
        let w = card.w;
        let h = card.h;

        let text_primary = solid(rt, 255, 255, 255, 0.98 * op)?;
        let text_secondary = solid(rt, 235, 242, 255, 0.92 * op)?;
        let text_muted = solid(rt, 203, 218, 240, 0.85 * op)?;
        let divider_brush = solid(rt, 148, 210, 255, 0.16 * op)?;
        let surface_brush = solid(rt, 12, 22, 42, 0.80 * op)?;
        let surface_hover = solid(rt, 22, 38, 70, 0.90 * op)?;

        unsafe {
            // =================================================================
            // 1. Titlebar (高度 44px)
            // =================================================================
            let tb_h = 44.0;
            self.hit_map.titlebar = RectF { x: x0, y: y0, w, h: tb_h };

            // 顶部拖拽抓手条 (y0 + 6.0，避开顶边流光)
            let handle_b = solid(rt, 255, 255, 255, 0.22 * op)?;
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: RectF { x: x0 + (w - 34.0) * 0.5, y: y0 + 6.0, w: 34.0, h: 3.0 }.to_d2d(),
                    radiusX: 1.5,
                    radiusY: 1.5,
                },
                &handle_b,
            );

            // 品牌 C Logo (19x19)
            let logo_rect = RectF { x: x0 + 14.0, y: y0 + 15.0, w: 19.0, h: 19.0 };
            if let Ok(lg) = linear_brush(
                rt,
                logo_rect.x,
                logo_rect.y,
                logo_rect.x + logo_rect.w,
                logo_rect.y + logo_rect.h,
                &[(0.0, rgba(56, 189, 248, op)), (1.0, rgba(99, 102, 241, op))],
            ) {
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: logo_rect.to_d2d(), radiusX: 6.0, radiusY: 6.0 },
                    &lg,
                );
            }
            draw_text(rt, "C", &self.formats.ui_bold_105, logo_rect, &text_primary);

            // 实测 "CodeBurn Live" 精确宽度，与 v1.0.0 胶囊对齐且保持 6px 呼吸间距
            let title_str = "CodeBurn Live";
            let title_w = self.measure_text_width(title_str, &self.formats.ui_semi_125);
            draw_text(
                rt,
                title_str,
                &self.formats.ui_semi_125,
                RectF { x: x0 + 40.0, y: y0 + 14.5, w: title_w + 2.0, h: 20.0 },
                &text_primary,
            );
            let ver_text = format!("v{APP_VERSION}");
            let ver_tw = self.measure_text_width(&ver_text, &self.formats.mono_med_10);
            let ver_rect = RectF {
                x: x0 + 40.0 + title_w + 6.0,
                y: y0 + 15.5,
                w: ver_tw + 12.0,
                h: 18.0,
            };
            let ver_bg = solid(rt, 148, 163, 184, 0.14 * op)?;
            let ver_bd = solid(rt, 148, 163, 184, 0.26 * op)?;
            let ver_fg = solid(rt, 186, 230, 253, 0.84 * op)?;
            fill_and_stroke_pill(rt, ver_rect, &ver_bg, &ver_bd);
            draw_text(rt, &ver_text, &self.formats.mono_med_10, ver_rect, &ver_fg);
            if matches!(input.update_status, UpdateStatus::Available { .. }) {
                let upd_dot = solid(rt, 52, 211, 153, op)?;
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: ver_rect.x + ver_rect.w - 1.5, y: ver_rect.y + 2.0 },
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    &upd_dot,
                );
            }

            // 右侧 "● 实时" 状态徽章（实测宽度）
            let live_label = if input.overview.hydrating {
                "索引中"
            } else if input.syncing {
                "同步中"
            } else {
                "实时"
            };
            let live_tw = self.measure_text_width(live_label, &self.formats.ui_med_105);
            let live_w = live_tw + 23.0;
            let live_rect = RectF { x: x0 + w - 12.0 - live_w, y: y0 + 15.0, w: live_w, h: 19.0 };
            let live_bg = solid(rt, 52, 211, 153, 0.14 * op)?;
            let live_bd = solid(rt, 52, 211, 153, 0.28 * op)?;
            let live_fg = solid(rt, 110, 231, 183, op)?;
            fill_and_stroke_pill(rt, live_rect, &live_bg, &live_bd);
            let dot_b = if input.syncing {
                solid(rt, 56, 189, 248, op)?
            } else {
                solid(rt, 52, 211, 153, op)?
            };
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: live_rect.x + 9.0, y: live_rect.y + 9.5 },
                    radiusX: 2.8,
                    radiusY: 2.8,
                },
                &dot_b,
            );
            draw_text(
                rt,
                live_label,
                &self.formats.ui_med_105,
                RectF { x: live_rect.x + 15.0, y: live_rect.y, w: live_tw + 4.0, h: live_rect.h },
                &live_fg,
            );

            // 右侧 "⚡ XX tok/s" 实时速率徽章（严格避让左侧版本号胶囊，避免窄空间重叠）
            if input.effective_tps >= 0.5 {
                let is_l = input.effective_tps >= LIGHTNING_THRESHOLD_TPS;
                let [pr, pg, pb] = input.aura.profile.primary_rgb;
                let sp_txt = if input.is_demo_speed {
                    format!("{} tok/s 演示", format_tps(input.effective_tps))
                } else {
                    format!("{} tok/s", format_tps(input.effective_tps))
                };
                let sp_tw = self.measure_text_width(&sp_txt, &self.formats.ui_semi_10_lead);
                let max_sp_w = (live_rect.x - 6.0 - (ver_rect.x + ver_rect.w + 8.0)).max(0.0);
                let sp_w = (sp_tw + 26.0).clamp(58.0, 130.0).min(max_sp_w);
                if sp_w >= 48.0 {
                    let sp_rect = RectF {
                        x: live_rect.x - 6.0 - sp_w,
                        y: y0 + 15.0,
                        w: sp_w,
                        h: 19.0,
                    };
                    let sp_bg = if is_l {
                        solid(rt, 34, 211, 238, 0.24 * op)?
                    } else {
                        solid(rt, pr, pg, pb, (0.14 + input.aura.profile.intensity * 0.12) * op)?
                    };
                    let sp_bd = if is_l {
                        solid(rt, 253, 224, 71, 0.80 * op)?
                    } else {
                        solid(rt, pr, pg, pb, 0.48 * op)?
                    };
                    fill_and_stroke_pill(rt, sp_rect, &sp_bg, &sp_bd);
                    let bolt_b = if is_l {
                        solid(rt, 254, 240, 138, op)?
                    } else {
                        solid(rt, 186, 230, 253, op)?
                    };
                    self.draw_lightning_glyph(rt, sp_rect.x + 10.0, sp_rect.y + 9.5, 9.5, &bolt_b, 1.3)?;
                    draw_text(
                        rt,
                        &sp_txt,
                        &self.formats.ui_semi_10_lead,
                        RectF { x: sp_rect.x + 17.0, y: sp_rect.y, w: (sp_rect.w - 20.0).max(20.0), h: sp_rect.h },
                        &text_primary,
                    );
                }
            }

            rt.DrawLine(
                D2D_POINT_2F { x: x0, y: y0 + tb_h },
                D2D_POINT_2F { x: x0 + w, y: y0 + tb_h },
                &divider_brush,
                1.0,
                None,
            );

            // =================================================================
            // 2. Summary Bar (先排右侧控件组确定 rx_left，再动态约束左侧文字防撞车！)
            // =================================================================
            let sb_y = y0 + tb_h;
            let sb_h = 42.0;
            let mut rx = x0 + w - 12.0;
            let btn_y = sb_y + 9.5;
            let btn_h = 23.0;

            // 矢量刷新按钮（270° 圆弧 + 箭头，彻底告别畸形字形 ↻）
            rx -= 24.0;
            let ref_rect = RectF { x: rx, y: btn_y, w: 24.0, h: btn_h };
            self.hit_map.refresh_btn = ref_rect;
            fill_and_stroke_pill(
                rt,
                ref_rect,
                if input.hovered_action == HitAction::ManualRefresh { &surface_hover } else { &surface_brush },
                &divider_brush,
            );
            self.draw_refresh_glyph(
                rt,
                ref_rect.x + ref_rect.w * 0.5,
                ref_rect.y + ref_rect.h * 0.5,
                4.6,
                &text_secondary,
            )?;

            // "$" 在线价格刷新按钮
            rx -= 24.0 + 5.0;
            let price_rect = RectF { x: rx, y: btn_y, w: 24.0, h: btn_h };
            self.hit_map.price_btn = price_rect;
            fill_and_stroke_pill(
                rt,
                price_rect,
                if input.hovered_action == HitAction::RefreshPricing { &surface_hover } else { &surface_brush },
                &divider_brush,
            );
            let p_fg = if input.refreshing_pricing { &text_muted } else { &text_secondary };
            draw_text(rt, "$", &self.formats.ui_bold_105, price_rect, p_fg);

            // 刷新间隔选择器（500ms ▾ 扩宽至 62px，留白充裕不顶边；展开时高亮边框并翻转箭头）
            let cad_open = input.open_dropdown == OpenDropdown::Cadence;
            let cad_arrow = if cad_open { "▴" } else { "▾" };
            let cad_label = if input.cadence_ms < 1000 {
                format!("{}ms {cad_arrow}", input.cadence_ms)
            } else {
                format!("{}s {cad_arrow}", input.cadence_ms / 1000)
            };
            let cad_tw = self.measure_text_width(&cad_label, &self.formats.ui_semi_10);
            let cad_w = (cad_tw + 18.0).max(if input.cadence_ms < 1000 { 62.0 } else { 46.0 });
            rx -= cad_w + 5.0;
            let cad_rect = RectF { x: rx, y: btn_y, w: cad_w, h: btn_h };
            self.hit_map.cadence_btn = cad_rect;
            let active_select_bg = solid(rt, 56, 189, 248, 0.20 * op)?;
            let active_select_bd = solid(rt, 56, 189, 248, 0.62 * op)?;
            fill_and_stroke_pill(
                rt,
                cad_rect,
                if cad_open {
                    &active_select_bg
                } else if input.hovered_action == HitAction::CadenceSelect {
                    &surface_hover
                } else {
                    &surface_brush
                },
                if cad_open { &active_select_bd } else { &divider_brush },
            );
            draw_text(rt, &cad_label, &self.formats.ui_semi_10, cad_rect, &text_primary);

            // 周期选择器（今日 ▾；展开时高亮并翻转箭头）
            let per_open = input.open_dropdown == OpenDropdown::Period;
            let per_arrow = if per_open { "▴" } else { "▾" };
            let per_label = format!("{} {per_arrow}", input.period.label());
            let per_tw = self.measure_text_width(&per_label, &self.formats.ui_semi_10);
            let per_w = (per_tw + 18.0).max(52.0);
            rx -= per_w + 5.0;
            let per_rect = RectF { x: rx, y: btn_y, w: per_w, h: btn_h };
            self.hit_map.period_btn = per_rect;
            fill_and_stroke_pill(
                rt,
                per_rect,
                if per_open {
                    &active_select_bg
                } else if input.hovered_action == HitAction::PeriodSelect {
                    &surface_hover
                } else {
                    &surface_brush
                },
                if per_open { &active_select_bd } else { &divider_brush },
            );
            draw_text(rt, &per_label, &self.formats.ui_semi_10, per_rect, &text_primary);

            // 左侧金额与统计（依据 rx 精确约束最大宽度 + 省略号，绝不碰撞右侧控件）
            let cost_str = format_cost(input.overview.cost);
            let cost_w = self.measure_text_width(&cost_str, &self.formats.ui_bold_16);
            draw_text(
                rt,
                &cost_str,
                &self.formats.ui_bold_16,
                RectF { x: x0 + 14.0, y: sb_y + 9.0, w: cost_w + 2.0, h: 24.0 },
                &text_primary,
            );
            let sub_meta = format!(
                "{} 次 · {} tok",
                format_int_commas(input.overview.calls),
                format_tokens(input.overview.total_tokens())
            );
            let sub_x = x0 + 14.0 + cost_w + 7.0;
            let sub_w = (rx - sub_x - 8.0).max(48.0);
            draw_text(
                rt,
                &sub_meta,
                &self.formats.ui_norm_115,
                RectF { x: sub_x, y: sb_y + 10.5, w: sub_w, h: 22.0 },
                &text_secondary,
            );

            rt.DrawLine(
                D2D_POINT_2F { x: x0, y: sb_y + sb_h },
                D2D_POINT_2F { x: x0 + w, y: sb_y + sb_h },
                &divider_brush,
                1.0,
                None,
            );

            // =================================================================
            // 3. Body Area: Active Harnesses + Model Call Ranking
            // =================================================================
            let footer_h = 44.0;
            let body_x = x0 + 12.0;
            let body_w = w - 24.0;
            let mut cur_y = sb_y + sb_h + 10.0;

            // --- 3A. 正在执行的 Harness ---
            self.draw_lightning_glyph(
                rt,
                body_x + 6.0,
                cur_y + 8.5,
                10.5,
                &solid(rt, 250, 204, 21, op)?,
                1.4,
            )?;
            let h_title = "正在执行的 HARNESS";
            let h_title_w = self.measure_text_width(h_title, &self.formats.ui_semi_11);
            draw_text(
                rt,
                h_title,
                &self.formats.ui_semi_11,
                RectF { x: body_x + 15.0, y: cur_y, w: h_title_w + 4.0, h: 17.0 },
                &text_secondary,
            );
            let h_cnt_str = input.live_sessions.len().to_string();
            let h_cnt_rect = RectF {
                x: body_x + 15.0 + h_title_w + 6.0,
                y: cur_y + 1.0,
                w: 22.0,
                h: 15.0,
            };
            let badge_bg = solid(rt, 56, 189, 248, 0.16 * op)?;
            let badge_bd = solid(rt, 56, 189, 248, 0.28 * op)?;
            let badge_fg = solid(rt, 186, 230, 253, op)?;
            fill_and_stroke_pill(rt, h_cnt_rect, &badge_bg, &badge_bd);
            draw_text(rt, &h_cnt_str, &self.formats.ui_semi_10, h_cnt_rect, &badge_fg);
            cur_y += 22.0;

            if input.live_sessions.is_empty() {
                let empty_rect = RectF { x: body_x, y: cur_y, w: body_w, h: 36.0 };
                let emp_bg = solid(rt, 10, 18, 36, 0.64 * op)?;
                let rr = D2D1_ROUNDED_RECT { rect: empty_rect.to_d2d(), radiusX: 12.0, radiusY: 12.0 };
                rt.FillRoundedRectangle(&rr, &emp_bg);
                rt.DrawRoundedRectangle(&rr, &divider_brush, 1.0, Some(&self.stroke_dashed));
                let empty_txt = if input.loading {
                    "正在扫描本地会话…"
                } else {
                    "当前暂无活跃任务（最近 10 分钟内无写入）"
                };
                draw_text(rt, empty_txt, &self.formats.ui_semi_115, empty_rect, &text_muted);
                cur_y += 46.0;
            } else {
                let card_h_item = 54.0;
                let gap = 6.0;
                let content_h = input.live_sessions.len() as f32 * (card_h_item + gap) - gap;
                let visible_h = content_h.min(168.0);
                let area = RectF { x: body_x, y: cur_y, w: body_w, h: visible_h };
                self.hit_map.harness_area = area;
                self.hit_map.harness_max_scroll = (content_h - visible_h).max(0.0);
                let scroll = input.harness_scroll.clamp(0.0, self.hit_map.harness_max_scroll);
                let card_item_w = if self.hit_map.harness_max_scroll > 0.5 {
                    body_w - 7.0
                } else {
                    body_w
                };

                rt.PushAxisAlignedClip(&area.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let gen_bg = solid(rt, 10, 34, 34, 0.80 * op)?;
                let gen_bd = solid(rt, 52, 211, 153, 0.44 * op)?;
                let chip_bg = solid(rt, 56, 189, 248, 0.13 * op)?;
                let chip_bd = solid(rt, 56, 189, 248, 0.24 * op)?;
                let sub_bg = solid(rt, 129, 140, 248, 0.22 * op)?;
                let sub_bd = solid(rt, 129, 140, 248, 0.42 * op)?;
                let sub_fg = solid(rt, 224, 231, 255, op)?;
                let run_bg = solid(rt, 52, 211, 153, 0.16 * op)?;
                let run_fg = solid(rt, 110, 231, 183, op)?;
                let wait_bg = solid(rt, 251, 191, 36, 0.16 * op)?;
                let wait_fg = solid(rt, 253, 230, 138, op)?;

                for (idx, sess) in input.live_sessions.iter().enumerate() {
                    let cy = cur_y + idx as f32 * (card_h_item + gap) - scroll;
                    if cy + card_h_item < area.y || cy > area.y + area.h {
                        continue;
                    }
                    let (idle, is_gen, card_tps) = eval_live_session_rate(sess, input.now_ms);
                    let cr = RectF { x: body_x, y: cy, w: card_item_w, h: card_h_item };
                    let rr = D2D1_ROUNDED_RECT { rect: cr.to_d2d(), radiusX: 12.0, radiusY: 12.0 };
                    rt.FillRoundedRectangle(&rr, if is_gen { &gen_bg } else { &surface_brush });
                    rt.DrawRoundedRectangle(&rr, if is_gen { &gen_bd } else { &divider_brush }, 1.0, None);

                    // 右上状态标签（与顶栏共用同一衰减口径，避免单卡与总速数值或状态打架）
                    let tag_text = if is_gen {
                        if card_tps >= 0.5 {
                            format!("● 生成中 · {} t/s", format_tps(card_tps))
                        } else {
                            format!("● 生成中 · {}", format_idle(idle))
                        }
                    } else {
                        format!("○ 等待 · {}", format_idle(idle))
                    };
                    let tag_tw = self.measure_text_width(&tag_text, &self.formats.ui_semi_10);
                    let tag_w = (tag_tw + 14.0).clamp(68.0, 132.0);
                    let tag_rect = RectF { x: cr.x + cr.w - 9.0 - tag_w, y: cr.y + 8.0, w: tag_w, h: 18.0 };
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: tag_rect.to_d2d(), radiusX: 9.0, radiusY: 9.0 },
                        if is_gen { &run_bg } else { &wait_bg },
                    );
                    draw_text(
                        rt,
                        &tag_text,
                        &self.formats.ui_semi_10,
                        tag_rect,
                        if is_gen { &run_fg } else { &wait_fg },
                    );

                    // 左上 Provider + Model Chip + Subagent Chip（全部实测宽度，零死空白）
                    let prov_name = format_provider_name(&sess.provider);
                    let prov_tw = self.measure_text_width(&prov_name, &self.formats.ui_semi_125);
                    let max_left_x = tag_rect.x - 6.0;
                    let prov_w = prov_tw.min((max_left_x - cr.x - 11.0).max(40.0));
                    draw_text(
                        rt,
                        &prov_name,
                        &self.formats.ui_semi_125,
                        RectF { x: cr.x + 11.0, y: cr.y + 8.0, w: prov_w + 2.0, h: 18.0 },
                        &text_primary,
                    );
                    let mut lx = cr.x + 11.0 + prov_w + 6.0;
                    if let Some(m) = sess.model.as_deref().filter(|s| !s.is_empty()) {
                        let sub_reserve = if sess.subagent_count.unwrap_or(0) > 0 { 68.0 } else { 0.0 };
                        let avail = max_left_x - lx - sub_reserve;
                        if avail > 36.0 {
                            let m_tw = self.measure_text_width(m, &self.formats.mono_med_105);
                            let mw = (m_tw + 14.0).min(avail);
                            let mr = RectF { x: lx, y: cr.y + 9.0, w: mw, h: 16.0 };
                            fill_and_stroke_pill(rt, mr, &chip_bg, &chip_bd);
                            draw_text(
                                rt,
                                m,
                                &self.formats.mono_med_105,
                                RectF { x: mr.x + 7.0, y: mr.y, w: (mr.w - 14.0).max(16.0), h: mr.h },
                                &badge_fg,
                            );
                            lx += mw + 5.0;
                        }
                    }
                    if let Some(sc) = sess.subagent_count.filter(|&c| c > 0) {
                        let avail = max_left_x - lx;
                        if avail > 44.0 {
                            let st = format!("Subagent ×{sc}");
                            let s_tw = self.measure_text_width(&st, &self.formats.ui_semi_10);
                            let sw = (s_tw + 12.0).min(avail);
                            let sr = RectF { x: lx, y: cr.y + 9.0, w: sw, h: 16.0 };
                            fill_and_stroke_pill(rt, sr, &sub_bg, &sub_bd);
                            draw_text(rt, &st, &self.formats.ui_semi_10, sr, &sub_fg);
                        }
                    }

                    // 底部行：项目名 · 分支 + Ctx 进度条
                    let proj_str = match sess.branch.as_deref().filter(|s| !s.is_empty()) {
                        Some(br) => format!(
                            "{} · {}",
                            if sess.project.is_empty() { "未知项目" } else { &sess.project },
                            br
                        ),
                        None => if sess.project.is_empty() {
                            "未知项目".to_string()
                        } else {
                            sess.project.clone()
                        },
                    };
                    let ctx_info = match (sess.context_tokens, sess.context_window) {
                        (Some(ct), Some(cw)) if cw > 0 => {
                            let pct = ((ct as f64 / cw as f64) * 100.0).round().clamp(0.0, 100.0) as u32;
                            Some((ct, cw, pct))
                        }
                        _ => None,
                    };
                    let fmt_ctx_compact = |n: u64| -> String {
                        if n >= 1_000_000 {
                            let m = n as f64 / 1_000_000.0;
                            if (m - m.round()).abs() < 0.05 {
                                format!("{}M", m.round() as u64)
                            } else {
                                format!("{m:.1}M")
                            }
                        } else if n >= 100_000 {
                            format!("{}K", ((n as f64) / 1_000.0).round() as u64)
                        } else if n >= 1_000 {
                            let k = n as f64 / 1_000.0;
                            if (k - k.round()).abs() < 0.05 {
                                format!("{}K", k.round() as u64)
                            } else {
                                format!("{k:.1}K")
                            }
                        } else {
                            n.to_string()
                        }
                    };
                    let ctx_layout = ctx_info.map(|(ct, cw, pct)| {
                        let ratio = format!("Ctx {}/{}", fmt_ctx_compact(ct), fmt_ctx_compact(cw));
                        let pct_s = format!("{pct}%");
                        let ratio_w = self.measure_text_width(&ratio, &self.formats.mono_med_10);
                        let pct_w = self.measure_text_width(&pct_s, &self.formats.ui_med_105).max(24.0);
                        let bar_w = 34.0_f32;
                        let total_w = ratio_w + 5.0 + bar_w + 5.0 + pct_w;
                        (ratio, ratio_w, pct_s, pct_w, bar_w, total_w, pct)
                    });
                    let right_reserve = ctx_layout
                        .as_ref()
                        .map(|(_, _, _, _, _, total_w, _)| total_w + 16.0)
                        .unwrap_or(10.0);
                    draw_text(
                        rt,
                        &proj_str,
                        &self.formats.ui_med_105,
                        RectF {
                            x: cr.x + 11.0,
                            y: cr.y + 31.0,
                            w: (cr.w - 16.0 - right_reserve).max(40.0),
                            h: 16.0,
                        },
                        &text_muted,
                    );
                    if let Some((ratio, ratio_w, pct_s, pct_w, bar_w, _, pct)) = ctx_layout {
                        let pct_x = cr.x + cr.w - 10.0 - pct_w;
                        let bar_x = pct_x - 5.0 - bar_w;
                        let ratio_x = bar_x - 5.0 - ratio_w;
                        draw_text(
                            rt,
                            &ratio,
                            &self.formats.mono_med_10,
                            RectF { x: ratio_x, y: cr.y + 31.5, w: ratio_w + 2.0, h: 15.0 },
                            &text_muted,
                        );
                        let bar_r = RectF { x: bar_x, y: cr.y + 37.0, w: bar_w, h: 4.0 };
                        let track_b = solid(rt, 255, 255, 255, 0.12 * op)?;
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: bar_r.to_d2d(), radiusX: 2.0, radiusY: 2.0 },
                            &track_b,
                        );
                        let fill_w = (bar_r.w * pct as f32 / 100.0).max(2.0);
                        let grad_stops = if pct >= 85 {
                            [(0.0, rgba(245, 158, 11, op)), (1.0, rgba(244, 63, 94, op))]
                        } else {
                            [(0.0, rgba(6, 182, 212, op)), (1.0, rgba(99, 102, 241, op))]
                        };
                        if let Ok(fb) = linear_brush(
                            rt,
                            bar_r.x,
                            bar_r.y,
                            bar_r.x + bar_r.w,
                            bar_r.y,
                            &grad_stops,
                        ) {
                            rt.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: RectF { x: bar_r.x, y: bar_r.y, w: fill_w, h: bar_r.h }.to_d2d(),
                                    radiusX: 2.0,
                                    radiusY: 2.0,
                                },
                                &fb,
                            );
                        }
                        let pct_brush = if pct >= 85 {
                            solid(rt, 253, 186, 116, op)?
                        } else {
                            text_muted.clone()
                        };
                        draw_text_aligned(
                            rt,
                            &pct_s,
                            &self.formats.ui_med_105,
                            RectF { x: pct_x, y: cr.y + 31.0, w: pct_w, h: 16.0 },
                            &pct_brush,
                            DWRITE_TEXT_ALIGNMENT_TRAILING,
                        );
                    }
                }
                rt.PopAxisAlignedClip();
                cur_y += visible_h + 12.0;
            }

            // --- 3B. 模型调用量排名（带精致矢量柱状图小图标，与上方 Harness 节奏统一）---
            let models_sorted = ranked_models(&input.overview.models, input.sort_by);
            self.draw_ranking_glyph(rt, body_x + 2.0, cur_y + 4.0, &solid(rt, 56, 189, 248, op)?);
            let m_title = "模型调用量排名";
            let m_title_w = self.measure_text_width(m_title, &self.formats.ui_semi_11);
            draw_text(
                rt,
                m_title,
                &self.formats.ui_semi_11,
                RectF { x: body_x + 15.0, y: cur_y, w: m_title_w + 4.0, h: 19.0 },
                &text_secondary,
            );
            let m_cnt_rect = RectF {
                x: body_x + 15.0 + m_title_w + 6.0,
                y: cur_y + 2.0,
                w: 24.0,
                h: 15.0,
            };
            fill_and_stroke_pill(rt, m_cnt_rect, &badge_bg, &badge_bd);
            draw_text(
                rt,
                &models_sorted.len().to_string(),
                &self.formats.ui_semi_10,
                m_cnt_rect,
                &badge_fg,
            );

            // 右侧排序切换药丸组：次数 | Token | 花费（总宽 128px，Token 留白宽松）
            let pills_w = 128.0;
            let pills_rect = RectF { x: body_x + body_w - pills_w, y: cur_y - 1.0, w: pills_w, h: 21.0 };
            let pills_bg = solid(rt, 255, 255, 255, 0.05 * op)?;
            fill_and_stroke_pill(rt, pills_rect, &pills_bg, &divider_brush);
            let active_pill_bg = solid(rt, 56, 189, 248, 0.34 * op)?;
            let seg_w = (pills_w - 4.0) / 3.0;
            for (i, metric) in SortMetric::ALL.iter().enumerate() {
                let sr = RectF {
                    x: pills_rect.x + 2.0 + i as f32 * seg_w,
                    y: pills_rect.y + 2.0,
                    w: seg_w,
                    h: pills_rect.h - 4.0,
                };
                match metric {
                    SortMetric::Calls => self.hit_map.sort_calls = sr,
                    SortMetric::Tokens => self.hit_map.sort_tokens = sr,
                    SortMetric::Cost => self.hit_map.sort_cost = sr,
                }
                let is_sel = input.sort_by == *metric;
                if is_sel {
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: sr.to_d2d(), radiusX: 8.5, radiusY: 8.5 },
                        &active_pill_bg,
                    );
                }
                draw_text(
                    rt,
                    metric.label(),
                    &self.formats.ui_semi_10,
                    sr,
                    if is_sel { &text_primary } else { &text_secondary },
                );
            }
            cur_y += 25.0;

            let footer_y = y0 + h - footer_h;
            let list_h = (footer_y - cur_y - 8.0).max(40.0);
            let list_area = RectF { x: body_x, y: cur_y, w: body_w, h: list_h };
            self.hit_map.model_area = list_area;

            if models_sorted.is_empty() {
                let emp_r = RectF { x: body_x, y: cur_y, w: body_w, h: 42.0 };
                let emp_bg = solid(rt, 10, 18, 36, 0.64 * op)?;
                let rr = D2D1_ROUNDED_RECT { rect: emp_r.to_d2d(), radiusX: 12.0, radiusY: 12.0 };
                rt.FillRoundedRectangle(&rr, &emp_bg);
                rt.DrawRoundedRectangle(&rr, &divider_brush, 1.0, Some(&self.stroke_dashed));
                let txt = if input.loading { "正在加载模型统计…" } else { "当前周期暂无模型调用记录" };
                draw_text(rt, txt, &self.formats.ui_semi_115, emp_r, &text_muted);
            } else {
                let row_h = 60.0;
                let gap = 6.0;
                let total_h = models_sorted.len() as f32 * (row_h + gap) - gap;
                self.hit_map.model_max_scroll = (total_h - list_h).max(0.0);
                let scroll = input.model_scroll.clamp(0.0, self.hit_map.model_max_scroll);

                let metric_val = |m: &TopModel| -> f64 {
                    match input.sort_by {
                        SortMetric::Calls => m.calls as f64,
                        SortMetric::Tokens => m.total_tokens() as f64,
                        SortMetric::Cost => m.cost,
                    }
                };
                let max_val = models_sorted.iter().map(metric_val).fold(0.0_f64, f64::max).max(1e-9);
                let sum_val: f64 = models_sorted.iter().map(metric_val).sum();

                rt.PushAxisAlignedClip(&list_area.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let bumped_bg = solid(rt, 56, 189, 248, 0.16 * op)?;
                let bumped_bd = solid(rt, 56, 189, 248, 0.48 * op)?;
                let bar_track = solid(rt, 255, 255, 255, 0.09 * op)?;
                let rank_def_bg = solid(rt, 255, 255, 255, 0.08 * op)?;
                let rank2_bg = solid(rt, 56, 189, 248, 0.22 * op)?;
                let rank2_fg = solid(rt, 125, 211, 252, op)?;
                let rank3_bg = solid(rt, 129, 140, 248, 0.24 * op)?;
                let rank3_fg = solid(rt, 199, 210, 254, op)?;
                let primary_val_fg = solid(rt, 224, 242, 254, op)?;
                let up_fg = solid(rt, 52, 211, 153, op)?;

                let row_w = if self.hit_map.model_max_scroll > 0.5 { body_w - 7.0 } else { body_w };

                for (index, model) in models_sorted.iter().enumerate() {
                    let ry = cur_y + index as f32 * (row_h + gap) - scroll;
                    if ry + row_h < list_area.y || ry > list_area.y + list_area.h {
                        continue;
                    }
                    let rank = index + 1;
                    let is_bumped = input.bumped_models.contains(&model.name);
                    let is_up = input.rank_ups.contains(&model.name);
                    let rr_rect = RectF { x: body_x, y: ry, w: row_w, h: row_h };
                    let rr = D2D1_ROUNDED_RECT { rect: rr_rect.to_d2d(), radiusX: 12.0, radiusY: 12.0 };
                    rt.FillRoundedRectangle(&rr, if is_bumped { &bumped_bg } else { &surface_brush });
                    rt.DrawRoundedRectangle(&rr, if is_bumped { &bumped_bd } else { &divider_brush }, 1.0, None);

                    // 排名徽章 (19x19)
                    let rk_r = RectF { x: rr_rect.x + 10.0, y: rr_rect.y + 8.0, w: 19.0, h: 19.0 };
                    let rk_rr = D2D1_ROUNDED_RECT { rect: rk_r.to_d2d(), radiusX: 6.0, radiusY: 6.0 };
                    let rk_fg = match rank {
                        1 => {
                            if let Ok(lg) = linear_brush(
                                rt,
                                rk_r.x,
                                rk_r.y,
                                rk_r.x + rk_r.w,
                                rk_r.y + rk_r.h,
                                &[(0.0, rgba(56, 189, 248, 0.36 * op)), (1.0, rgba(99, 102, 241, 0.36 * op))],
                            ) {
                                rt.FillRoundedRectangle(&rk_rr, &lg);
                            }
                            rt.DrawRoundedRectangle(&rk_rr, &solid(rt, 56, 189, 248, 0.42 * op)?, 1.0, None);
                            &primary_val_fg
                        }
                        2 => {
                            rt.FillRoundedRectangle(&rk_rr, &rank2_bg);
                            &rank2_fg
                        }
                        3 => {
                            rt.FillRoundedRectangle(&rk_rr, &rank3_bg);
                            &rank3_fg
                        }
                        _ => {
                            rt.FillRoundedRectangle(&rk_rr, &rank_def_bg);
                            &text_secondary
                        }
                    };
                    draw_text(rt, &rank.to_string(), &self.formats.ui_bold_105, rk_r, rk_fg);

                    let val = metric_val(model);
                    let tokens = model.total_tokens();
                    let primary_str = match input.sort_by {
                        SortMetric::Tokens => format!("{} tok", format_tokens(tokens)),
                        SortMetric::Cost => format_cost(model.cost),
                        SortMetric::Calls => format!("{} 次", format_int_commas(model.calls)),
                    };
                    let pv_w = (self.measure_text_width(&primary_str, &self.formats.ui_semi_125) + 4.0)
                        .clamp(42.0, 96.0);
                    let pv_rect = RectF {
                        x: rr_rect.x + rr_rect.w - 10.0 - pv_w,
                        y: rr_rect.y + 8.0,
                        w: pv_w,
                        h: 19.0,
                    };
                    draw_text_aligned(
                        rt,
                        &primary_str,
                        &self.formats.ui_semi_125,
                        pv_rect,
                        &primary_val_fg,
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                    );

                    let name_x = rk_r.x + rk_r.w + 7.0;
                    let name_max_w = (pv_rect.x - name_x - if is_up { 18.0 } else { 6.0 }).max(40.0);
                    let name_tw = self.measure_text_width(&model.name, &self.formats.mono_semi_12);
                    draw_text(
                        rt,
                        &model.name,
                        &self.formats.mono_semi_12,
                        RectF { x: name_x, y: rr_rect.y + 8.0, w: name_max_w, h: 19.0 },
                        &text_primary,
                    );
                    if is_up {
                        let up_x = name_x + name_tw.min(name_max_w) + 4.0;
                        draw_text(
                            rt,
                            "▲",
                            &self.formats.ui_semi_10,
                            RectF { x: up_x, y: rr_rect.y + 8.0, w: 12.0, h: 19.0 },
                            &up_fg,
                        );
                    }

                    // 进度条
                    let bar_r = RectF { x: rr_rect.x + 10.0, y: rr_rect.y + 32.0, w: rr_rect.w - 20.0, h: 4.0 };
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: bar_r.to_d2d(), radiusX: 2.0, radiusY: 2.0 },
                        &bar_track,
                    );
                    let fill_frac = ((val / max_val) as f32).clamp(0.04, 1.0);
                    if let Ok(fb) = linear_brush(
                        rt,
                        bar_r.x,
                        bar_r.y,
                        bar_r.x + bar_r.w,
                        bar_r.y,
                        &[(0.0, rgba(56, 189, 248, 0.92 * op)), (1.0, rgba(129, 140, 248, 0.92 * op))],
                    ) {
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: RectF { x: bar_r.x, y: bar_r.y, w: bar_r.w * fill_frac, h: bar_r.h }.to_d2d(),
                                radiusX: 2.0,
                                radiusY: 2.0,
                            },
                            &fb,
                        );
                    }

                    // 底部占比与明细
                    let share = if sum_val > 0.0 { val / sum_val * 100.0 } else { 0.0 };
                    draw_text(
                        rt,
                        &format!("占比 {share:.1}%"),
                        &self.formats.ui_med_105,
                        RectF { x: rr_rect.x + 10.0, y: rr_rect.y + 39.0, w: 78.0, h: 15.0 },
                        &text_muted,
                    );
                    let detail = format!(
                        "{} 次 · {} tok · {}",
                        format_int_commas(model.calls),
                        format_tokens(tokens),
                        format_cost(model.cost)
                    );
                    draw_text_aligned(
                        rt,
                        &detail,
                        &self.formats.ui_med_105,
                        RectF { x: rr_rect.x + 88.0, y: rr_rect.y + 39.0, w: rr_rect.w - 98.0, h: 15.0 },
                        &text_muted,
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                    );
                }

                if self.hit_map.model_max_scroll > 0.5 {
                    let thumb_h = (list_h * (list_h / total_h)).clamp(24.0_f32.min(list_h), list_h);
                    let thumb_y = list_area.y + (scroll / self.hit_map.model_max_scroll) * (list_h - thumb_h);
                    let sb_b = solid(rt, 148, 210, 255, 0.28 * op)?;
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: RectF { x: list_area.x + list_area.w - 3.5, y: thumb_y, w: 3.5, h: thumb_h }.to_d2d(),
                            radiusX: 1.75,
                            radiusY: 1.75,
                        },
                        &sb_b,
                    );
                }
                rt.PopAxisAlignedClip();
            }

            // =================================================================
            // 4. Footer (底部 44px，配矢量斜箭头 ↗)
            // =================================================================
            rt.DrawLine(
                D2D_POINT_2F { x: x0, y: footer_y },
                D2D_POINT_2F { x: x0 + w, y: footer_y },
                &divider_brush,
                1.0,
                None,
            );

            let web_w = 112.0;
            let web_rect = RectF {
                x: x0 + w - 12.0 - web_w,
                y: footer_y + 9.0,
                w: web_w,
                h: 26.0,
            };
            self.hit_map.open_web_btn = web_rect;
            let web_alpha = if input.hovered_action == HitAction::OpenWeb { 0.38 } else { 0.24 };
            if let Ok(wb) = linear_brush(
                rt,
                web_rect.x,
                web_rect.y,
                web_rect.x + web_rect.w,
                web_rect.y + web_rect.h,
                &[
                    (0.0, rgba(56, 189, 248, web_alpha * op)),
                    (1.0, rgba(99, 102, 241, web_alpha * op)),
                ],
            ) {
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: web_rect.to_d2d(), radiusX: 13.0, radiusY: 13.0 },
                    &wb,
                );
            }
            let web_bd = solid(
                rt,
                56,
                189,
                248,
                if input.hovered_action == HitAction::OpenWeb { 0.76 * op } else { 0.48 * op },
            )?;
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: web_rect.to_d2d(), radiusX: 13.0, radiusY: 13.0 },
                &web_bd,
                1.0,
                None,
            );
            let web_fg = solid(rt, 224, 242, 254, op)?;
            if input.opening_web {
                draw_text(rt, "正在启动 Web…", &self.formats.ui_semi_115, web_rect, &web_fg);
            } else {
                draw_text(
                    rt,
                    "查看完整数据",
                    &self.formats.ui_semi_115,
                    RectF { x: web_rect.x + 4.0, y: web_rect.y, w: web_rect.w - 20.0, h: web_rect.h },
                    &web_fg,
                );
                self.draw_external_arrow_glyph(
                    rt,
                    web_rect.x + web_rect.w - 15.0,
                    web_rect.y + web_rect.h * 0.5,
                    &web_fg,
                );
            }

            let left_max_w = (web_rect.x - x0 - 20.0).max(60.0);
            match input.update_status {
                UpdateStatus::Available { version, .. } => {
                    let upd_txt = format!("↑ 更新至 v{version}");
                    let upd_tw = self.measure_text_width(&upd_txt, &self.formats.ui_semi_11);
                    let upd_min_w = 92.0_f32.min(left_max_w);
                    let upd_w = (upd_tw + 20.0).clamp(upd_min_w, left_max_w);
                    let upd_rect = RectF {
                        x: x0 + 12.0,
                        y: footer_y + 9.0,
                        w: upd_w,
                        h: 26.0,
                    };
                    self.hit_map.update_btn = upd_rect;
                    let is_hov = input.hovered_action == HitAction::UpdateAction;
                    let upd_bg = solid(rt, 16, 185, 129, if is_hov { 0.34 * op } else { 0.22 * op })?;
                    let upd_bd = solid(rt, 52, 211, 153, if is_hov { 0.82 * op } else { 0.56 * op })?;
                    let upd_fg = solid(rt, 167, 243, 208, op)?;
                    fill_and_stroke_pill(rt, upd_rect, &upd_bg, &upd_bd);
                    draw_text(rt, &upd_txt, &self.formats.ui_semi_115, upd_rect, &upd_fg);
                }
                UpdateStatus::Downloading { version, percent } => {
                    let dl_txt = format!("正在下载 v{version} ({percent}%)…");
                    let dl_fg = solid(rt, 125, 211, 252, op)?;
                    draw_text(
                        rt,
                        &dl_txt,
                        &self.formats.ui_med_105,
                        RectF { x: x0 + 12.0, y: footer_y + 7.0, w: left_max_w, h: 16.0 },
                        &dl_fg,
                    );
                    let bar_w = left_max_w.min(180.0);
                    let track = RectF { x: x0 + 12.0, y: footer_y + 27.0, w: bar_w, h: 4.0 };
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: track.to_d2d(), radiusX: 2.0, radiusY: 2.0 },
                        &solid(rt, 255, 255, 255, 0.14 * op)?,
                    );
                    let fill_w = (bar_w * (*percent as f32 / 100.0)).max(3.0);
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: RectF { x: track.x, y: track.y, w: fill_w, h: track.h }.to_d2d(),
                            radiusX: 2.0,
                            radiusY: 2.0,
                        },
                        &solid(rt, 56, 189, 248, 0.95 * op)?,
                    );
                }
                UpdateStatus::Installing { version } => {
                    let inst_txt = format!("校验通过，正在升级 v{version}…");
                    draw_text(
                        rt,
                        &inst_txt,
                        &self.formats.ui_med_105,
                        RectF { x: x0 + 12.0, y: footer_y + 12.0, w: left_max_w, h: 20.0 },
                        &solid(rt, 110, 231, 183, op)?,
                    );
                }
                UpdateStatus::Checking => {
                    draw_text(
                        rt,
                        "正在检查新版本…",
                        &self.formats.ui_med_105,
                        RectF { x: x0 + 12.0, y: footer_y + 12.0, w: left_max_w, h: 20.0 },
                        &solid(rt, 125, 211, 252, op)?,
                    );
                }
                _ => {
                    let (status_txt, status_brush) = if let Some(err) = input.error_msg {
                        (err.to_string(), solid(rt, 252, 165, 165, op)?)
                    } else if let Some(notice) = input.update_notice {
                        (notice.to_string(), solid(rt, 125, 211, 252, op)?)
                    } else if let Some(notice) = input.pricing_notice {
                        (notice.to_string(), solid(rt, 125, 211, 252, op)?)
                    } else if let Some(hms) = input.overview.synced_at_hms.as_deref() {
                        (format!("上次同步 {hms}"), text_muted)
                    } else {
                        ("准备就绪".to_string(), text_muted)
                    };
                    draw_text(
                        rt,
                        &status_txt,
                        &self.formats.ui_med_105,
                        RectF { x: x0 + 12.0, y: footer_y + 12.0, w: left_max_w, h: 20.0 },
                        &status_brush,
                    );
                }
            }

            // =================================================================
            // 5. 自绘暗色毛玻璃下拉菜单浮层（彻底替代系统原生白底菜单）
            // =================================================================
            if input.open_dropdown != OpenDropdown::None && op > 0.5 {
                self.draw_dropdown_overlay(rt, card, input)?;
            }
        }

        Ok(())
    }

    /// Direct2D 自绘暗色毛玻璃下拉菜单（贴合整体深海通透玻璃质感、带柔和阴影与高亮选态）
    fn draw_dropdown_overlay(
        &mut self,
        rt: &ID2D1RenderTarget,
        card: RectF,
        input: &RenderInput<'_>,
    ) -> windows::core::Result<()> {
        let op = input.panel_opacity;
        let (anchor, items): (RectF, Vec<(&'static str, bool)>) = match input.open_dropdown {
            OpenDropdown::Period => (
                self.hit_map.period_btn,
                Period::ALL.iter().map(|&p| (p.label(), p == input.period)).collect(),
            ),
            OpenDropdown::Cadence => (
                self.hit_map.cadence_btn,
                CADENCE_CHOICES
                    .iter()
                    .map(|&(ms, label)| (label, ms == input.cadence_ms))
                    .collect(),
            ),
            OpenDropdown::None => return Ok(()),
        };
        if items.is_empty() {
            return Ok(());
        }

        let row_h = 28.0_f32;
        let pad_x = 5.0_f32;
        let pad_y = 5.0_f32;
        let gap = 2.0_f32;

        let max_tw = items
            .iter()
            .map(|(lbl, _)| self.measure_text_width(lbl, &self.formats.ui_med_105))
            .fold(0.0_f32, f32::max);
        let menu_w = (max_tw + 46.0).max(anchor.w + 20.0).clamp(92.0, 184.0);
        let menu_h =
            pad_y * 2.0 + (items.len() as f32) * row_h + (items.len().saturating_sub(1) as f32) * gap;
        // 右侧与触发按钮对齐，并安全约束在面板左右留白之内
        let menu_min_x = card.x + 10.0;
        let menu_max_x = (card.x + card.w - menu_w - 10.0).max(menu_min_x);
        let menu_x = (anchor.x + anchor.w - menu_w).clamp(menu_min_x, menu_max_x);
        let menu_y = anchor.y + anchor.h + 5.0;
        let menu_rect = RectF { x: menu_x, y: menu_y, w: menu_w, h: menu_h };

        self.hit_map.dropdown_rect = Some(menu_rect);
        self.hit_map.dropdown_items.clear();

        unsafe {
            // 1. 多层柔和暗色环境阴影，让浮层清晰浮起于 Harness 卡片之上
            for (dy, expand, alpha) in [(10.0_f32, 6.0_f32, 0.14_f32), (6.0, 3.5, 0.24), (2.5, 1.5, 0.34)] {
                let sh_r = RectF {
                    x: menu_rect.x - expand,
                    y: menu_rect.y + dy - expand * 0.4,
                    w: menu_rect.w + expand * 2.0,
                    h: menu_rect.h + expand * 1.4,
                };
                let sh_b = solid(rt, 2, 6, 16, alpha * op)?;
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: sh_r.to_d2d(),
                        radiusX: 10.0 + expand * 0.5,
                        radiusY: 10.0 + expand * 0.5,
                    },
                    &sh_b,
                );
            }

            // 2. 深海毛玻璃底板 + 左上角极淡青色高光
            let menu_rr = D2D1_ROUNDED_RECT {
                rect: menu_rect.to_d2d(),
                radiusX: 10.0,
                radiusY: 10.0,
            };
            let menu_bg = solid(rt, 9, 17, 34, 0.96 * op)?;
            rt.FillRoundedRectangle(&menu_rr, &menu_bg);
            if let Ok(sheen) = radial_brush(
                rt,
                menu_rect.x + 8.0,
                menu_rect.y + 4.0,
                menu_rect.w * 1.15,
                menu_rect.h * 0.9,
                &[(0.0, rgba(56, 189, 248, 0.14 * op)), (0.7, rgba(56, 189, 248, 0.0))],
            ) {
                rt.FillRoundedRectangle(&menu_rr, &sheen);
            }
            // 玻璃外描边 + 顶部细微高光丝
            let menu_bd = solid(rt, 148, 210, 255, 0.36 * op)?;
            rt.DrawRoundedRectangle(&menu_rr, &menu_bd, 1.0, None);
            let top_glint = solid(rt, 255, 255, 255, 0.14 * op)?;
            rt.DrawLine(
                D2D_POINT_2F { x: menu_rect.x + 12.0, y: menu_rect.y + 1.0 },
                D2D_POINT_2F { x: menu_rect.x + menu_rect.w - 12.0, y: menu_rect.y + 1.0 },
                &top_glint,
                0.8,
                None,
            );

            // 3. 逐项绘制选项行 + 悬停态 + 选中态矢量对勾
            let hover_bg = solid(rt, 56, 189, 248, 0.24 * op)?;
            let hover_bd = solid(rt, 125, 211, 252, 0.46 * op)?;
            let sel_bg = solid(rt, 56, 189, 248, 0.13 * op)?;
            let sel_bd = solid(rt, 56, 189, 248, 0.26 * op)?;
            let txt_hover = solid(rt, 255, 255, 255, 0.98 * op)?;
            let txt_sel = solid(rt, 224, 242, 254, 0.98 * op)?;
            let txt_norm = solid(rt, 212, 224, 242, 0.90 * op)?;
            let check_b = solid(rt, 56, 189, 248, 0.96 * op)?;

            for (idx, &(label, is_selected)) in items.iter().enumerate() {
                let iy = menu_rect.y + pad_y + (idx as f32) * (row_h + gap);
                let item_rect = RectF {
                    x: menu_rect.x + pad_x,
                    y: iy,
                    w: menu_rect.w - pad_x * 2.0,
                    h: row_h,
                };
                self.hit_map.dropdown_items.push(item_rect);

                let is_hovered = input.hovered_action == HitAction::DropdownItem(idx);
                let item_rr = D2D1_ROUNDED_RECT {
                    rect: item_rect.to_d2d(),
                    radiusX: 7.0,
                    radiusY: 7.0,
                };
                if is_hovered {
                    rt.FillRoundedRectangle(&item_rr, &hover_bg);
                    rt.DrawRoundedRectangle(&item_rr, &hover_bd, 0.9, None);
                } else if is_selected {
                    rt.FillRoundedRectangle(&item_rr, &sel_bg);
                    rt.DrawRoundedRectangle(&item_rr, &sel_bd, 0.8, None);
                }

                let fg = if is_hovered {
                    &txt_hover
                } else if is_selected {
                    &txt_sel
                } else {
                    &txt_norm
                };
                draw_text(
                    rt,
                    label,
                    &self.formats.ui_med_105,
                    RectF {
                        x: item_rect.x + 10.0,
                        y: item_rect.y,
                        w: item_rect.w - 28.0,
                        h: item_rect.h,
                    },
                    fg,
                );
                if is_selected {
                    self.draw_check_glyph(
                        rt,
                        item_rect.x + item_rect.w - 13.0,
                        item_rect.y + item_rect.h * 0.5,
                        8.5,
                        &check_b,
                        1.55,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// 最高层级特效 source-over 通道：严格内向羽化底晕 + 极淡玻璃裂纹蚀痕
    fn draw_aura_base_pass(
        &self,
        rt: &ID2D1RenderTarget,
        card: RectF,
        card_r: f32,
        input: &RenderInput<'_>,
    ) -> windows::core::Result<()> {
        let sim = input.aura;
        let p = &sim.profile;
        let is_compact = card.w <= 96.0;
        // 确保外圈柔和羽化层 (inset + inward_off >= width*0.5) 绝不被容器外边界一刀切平
        let inset = if is_compact { 1.80 } else { 2.10 };

        let [a0, a1, _] = p.track_alphas;
        let overlap_atten = 1.0 / (1.0 + 0.18 * a1);
        let tracks = [
            (0.0_f32, a0, p.primary_rgb),
            (
                0.5_f32,
                a1,
                if sim.smoothed_crack_level > 0.05 { [255, 224, 72] } else { p.secondary_rgb },
            ),
        ];
        let samples = if is_compact { 84 } else { 112 };
        let (outer_w, outer_a, inward_off, max_a) = if is_compact {
            // inset 1.80 + inward 1.95 = 3.75 >= 7.4/2 = 3.70 -> 外侧 100% 完整羽化不切平
            (7.4_f32, 0.14_f32, 1.95_f32, 0.22_f32)
        } else {
            // inset 2.10 + inward 3.55 = 5.65 >= 11.2/2 = 5.60
            (11.2_f32, 0.15_f32, 3.55_f32, 0.24_f32)
        };

        for (offset, alpha, rgb) in tracks {
            if alpha <= 0.01 {
                continue;
            }
            // 以流光最亮峰值锚定曲率等速相位，尾部按真弧长刚性展开（过弯不加速、不伸缩、绝不首尾相连）
            let peak_arc_u =
                map_perceptual_u_to_arc_u(card.w, card.h, card_r, inset, sim.phase + offset);
            let head_arc_u = (peak_arc_u + p.trail_fraction * 0.20) % 1.0;
            let pts = sample_track_points(card, card_r, inset, head_arc_u, p.trail_fraction, samples);
            let gain = (0.94 + 0.16 * p.intensity) * overlap_atten * alpha;
            self.stroke_ribbon_layer(rt, &pts, rgb, outer_w, outer_a, 1.45, 0.78, inward_off, 0.0, max_a, gain)?;
        }

        // 500+ 瞬态细裂纹闪电的极淡玻璃蚀痕底衬（仅主干，整条 PathGeometry 一次绘制无折点叠色）
        if !sim.crack_trees.is_empty() {
            let level_norm = clamp01(sim.smoothed_crack_level).max(0.35);
            let now_f = input.now_ms as f32;
            for tree in &sim.crack_trees {
                let reach = clamp01(tree.age / 0.045);
                let life_rem = clamp01(1.0 - tree.age / tree.max_age);
                let flicker = if life_rem > 0.65 {
                    1.0
                } else {
                    0.58 + 0.42 * (now_f * 0.14 + tree.flicker_seed).sin().abs()
                };
                let max_op = if is_compact { 0.80 } else { 0.90 };
                let tree_alpha = life_rem.powf(1.35) * flicker * max_op * (0.65 + 0.35 * level_norm);
                if tree_alpha <= 0.01 {
                    continue;
                }
                let shadow_b = solid(rt, 3, 8, 22, 0.26 * tree_alpha)?;
                let lw = if is_compact { 0.65 } else { 1.10 };
                self.stroke_crack_polylines(rt, card.x, card.y, &tree.polylines, 0, 0, reach, &shadow_b, lw);
            }
        }

        Ok(())
    }

    /// 最高层级特效 lighter 加法辉光通道：无缝内发光底环 + 4 层柔和流光 + 极细无亮珠裂纹闪电
    fn draw_aura_additive_pass(
        &self,
        rt: &ID2D1RenderTarget,
        card: RectF,
        card_r: f32,
        input: &RenderInput<'_>,
    ) -> windows::core::Result<()> {
        let sim = input.aura;
        let p = &sim.profile;
        let is_compact = card.w <= 96.0;
        let inset = if is_compact { 1.80 } else { 2.10 };

        unsafe {
            // 1A. 无缝柔和内发光底座环
            if p.rim_alpha > 0.005 {
                let pulse_speed = 0.0032 + p.intensity * 0.0055;
                let pulse = 0.88 + 0.12 * ((input.now_ms as f32) * pulse_speed).sin();
                let [pr, pg, pb] = p.primary_rgb;
                let rr_halo = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: card.x + inset + 0.6,
                        top: card.y + inset + 0.6,
                        right: card.x + card.w - inset - 0.6,
                        bottom: card.y + card.h - inset - 0.6,
                    },
                    radiusX: (card_r - inset - 0.6).max(0.0),
                    radiusY: (card_r - inset - 0.6).max(0.0),
                };
                let halo_b = solid(rt, pr, pg, pb, p.rim_alpha * 0.16 * pulse)?;
                rt.DrawRoundedRectangle(&rr_halo, &halo_b, if is_compact { 3.0 } else { 4.0 }, None);
                let rr_core = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: card.x + inset,
                        top: card.y + inset,
                        right: card.x + card.w - inset,
                        bottom: card.y + card.h - inset,
                    },
                    radiusX: (card_r - inset).max(0.0),
                    radiusY: (card_r - inset).max(0.0),
                };
                let rim_b = solid(rt, pr, pg, pb, p.rim_alpha * 0.42 * pulse)?;
                rt.DrawRoundedRectangle(&rr_core, &rim_b, if is_compact { 1.2 } else { 1.5 }, None);
            }

            // 1B. 恒定饱满宽度、鲜亮高饱和电光色带、曲率视觉等速、双轨对称永不首尾相连
            let [a0, a1, _] = p.track_alphas;
            let overlap_atten = 1.0 / (1.0 + 0.18 * a1);
            let tracks = [
                (0.0_f32, a0, p.primary_rgb),
                (
                    0.5_f32,
                    a1,
                    if sim.smoothed_crack_level > 0.05 { [255, 224, 72] } else { p.secondary_rgb },
                ),
            ];
            let samples = if is_compact { 84 } else { 112 };

            // 每层均满足 inset + inward_offset >= width * 0.5，杜绝左右外缘被 clip 切平！
            let add_layers: &[(f32, f32, f32, f32, f32, bool, f32, f32)] = if is_compact {
                // (width, alpha, tail_pow, peak_frac, inward_offset, is_white, start_frac, max_alpha)
                &[
                    (5.8, 0.28, 1.38, 0.78, 1.20, false, 0.0, 0.36),
                    (3.9, 0.54, 1.30, 0.79, 0.45, false, 0.02, 0.66),
                    (2.65, 0.90, 1.22, 0.80, 0.0, false, 0.04, 0.96),
                    (1.15, 0.74, 1.65, 0.81, 0.0, true, 0.32, 0.82),
                ]
            } else {
                &[
                    (8.4, 0.30, 1.38, 0.78, 2.15, false, 0.0, 0.38),
                    (5.5, 0.58, 1.30, 0.79, 0.75, false, 0.02, 0.70),
                    (3.55, 0.92, 1.22, 0.80, 0.0, false, 0.04, 0.96),
                    (1.50, 0.78, 1.65, 0.81, 0.0, true, 0.30, 0.85),
                ]
            };

            for (offset, alpha, rgb) in tracks {
                if alpha <= 0.01 {
                    continue;
                }
                let peak_arc_u =
                    map_perceptual_u_to_arc_u(card.w, card.h, card_r, inset, sim.phase + offset);
                let head_arc_u = (peak_arc_u + p.trail_fraction * 0.20) % 1.0;
                let pts =
                    sample_track_points(card, card_r, inset, head_arc_u, p.trail_fraction, samples);
                let gain = (0.94 + 0.16 * p.intensity) * overlap_atten * alpha;
                for &(w, a, tpow, peak, ioff, is_w, sfrac, max_a) in add_layers {
                    let col = if is_w { [255, 255, 255] } else { rgb };
                    self.stroke_ribbon_layer(rt, &pts, col, w, a, tpow, peak, ioff, sfrac, max_a, gain)?;
                }
            }

            // 1C. 精致微电火花
            for sp in &sim.sparks {
                let lr = (sp.life / sp.max_life).clamp(0.0, 1.0);
                let r_sp = sp.size * (0.45 + 0.55 * lr);
                let [sr, sg, sb] = sp.rgb;
                let sx = card.x + sp.x;
                let sy = card.y + sp.y;
                if let Ok(glow) = radial_brush(
                    rt,
                    sx,
                    sy,
                    r_sp * 2.2,
                    r_sp * 2.2,
                    &[(0.0, rgba(sr, sg, sb, lr * 0.68)), (1.0, rgba(sr, sg, sb, 0.0))],
                ) {
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: sx, y: sy },
                            radiusX: r_sp * 2.2,
                            radiusY: r_sp * 2.2,
                        },
                        &glow,
                    );
                }
            }

            // 2. >= 500 tok/s 最高层级瞬态极细裂纹闪电（PathGeometry + Flat/Bevel，零折点亮珠，胶囊更纤细不糊字）
            if !sim.crack_trees.is_empty() {
                let level_norm = clamp01(sim.smoothed_crack_level).max(0.35);
                let now_f = input.now_ms as f32;
                for tree in &sim.crack_trees {
                    let reach = clamp01(tree.age / 0.045);
                    let life_rem = clamp01(1.0 - tree.age / tree.max_age);
                    let flicker = if life_rem > 0.65 {
                        1.0
                    } else {
                        0.58 + 0.42 * (now_f * 0.14 + tree.flicker_seed).sin().abs()
                    };
                    let max_op = if is_compact { 0.80 } else { 0.90 };
                    let tree_alpha = life_rem.powf(1.35) * flicker * max_op * (0.65 + 0.35 * level_norm);
                    if tree_alpha <= 0.01 {
                        continue;
                    }
                    let [hr, hg, hb] = tree.hue_rgb;
                    let [ar, ag, ab] = tree.accent_rgb;

                    // 轻柔纤细外电晕（胶囊收细至 1.55 / 0.90px，彻底杜绝糊字）
                    let corona_outer = solid(rt, hr, hg, hb, tree_alpha * if is_compact { 0.10 } else { 0.15 })?;
                    self.stroke_crack_polylines(
                        rt, card.x, card.y, &tree.polylines, 0, 1, reach, &corona_outer,
                        if is_compact { 1.55 } else { 2.8 },
                    );
                    let corona_inner = solid(rt, hr, hg, hb, tree_alpha * if is_compact { 0.22 } else { 0.28 })?;
                    self.stroke_crack_polylines(
                        rt, card.x, card.y, &tree.polylines, 0, 1, reach, &corona_inner,
                        if is_compact { 0.90 } else { 1.75 },
                    );

                    // 极细彩色裂纹电脉（胶囊 0.54/0.35/0.22px，面板 1.05/0.68/0.42px）
                    for order in 0..=2u8 {
                        let (cr, cg, cb) = if order == 2 { (ar, ag, ab) } else { (hr, hg, hb) };
                        let oa = match order { 0 => 0.92, 1 => 0.76, _ => 0.56 };
                        let lw = match (is_compact, order) {
                            (true, 0) => 0.54,
                            (true, 1) => 0.35,
                            (true, _) => 0.22,
                            (false, 0) => 1.05,
                            (false, 1) => 0.68,
                            (false, _) => 0.42,
                        };
                        let b = solid(rt, cr, cg, cb, tree_alpha * oa)?;
                        self.stroke_crack_polylines(rt, card.x, card.y, &tree.polylines, order, order, reach, &b, lw);
                    }

                    // 发丝级纯白锐利电芯（胶囊 0.28/0.18/0.12px，面板 0.56/0.36/0.22px）
                    for order in 0..=2u8 {
                        let oa = match order { 0 => 0.94, 1 => 0.78, _ => 0.52 };
                        let lw = match (is_compact, order) {
                            (true, 0) => 0.28,
                            (true, 1) => 0.18,
                            (true, _) => 0.12,
                            (false, 0) => 0.56,
                            (false, 1) => 0.36,
                            (false, _) => 0.22,
                        };
                        let wb = solid(rt, 255, 255, 255, tree_alpha * oa)?;
                        self.stroke_crack_polylines(rt, card.x, card.y, &tree.polylines, order, order, reach, &wb, lw);
                    }

                    // 克制的初劈微小电火花（无突兀贴边黄球）
                    if life_rem > 0.58 {
                        let br = (if is_compact { 2.0 } else { 3.6 }) * life_rem;
                        let bx = card.x + tree.breach.x;
                        let by = card.y + tree.breach.y;
                        if let Ok(bg) = radial_brush(
                            rt,
                            bx,
                            by,
                            br,
                            br,
                            &[
                                (0.0, rgba(255, 255, 255, 0.70 * tree_alpha)),
                                (0.45, rgba(hr, hg, hb, 0.35 * tree_alpha)),
                                (1.0, rgba(hr, hg, hb, 0.0)),
                            ],
                        ) {
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: D2D_POINT_2F { x: bx, y: by },
                                    radiusX: br,
                                    radiusY: br,
                                },
                                &bg,
                            );
                        }
                    }
                }
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_ribbon_layer(
        &self,
        rt: &ID2D1RenderTarget,
        pts: &[PerimeterSample],
        rgb: Rgb,
        width: f32,
        base_alpha: f32,
        tail_pow: f32,
        peak_frac: f32,
        inward_offset: f32,
        start_frac: f32,
        max_alpha: f32,
        energy_gain: f32,
    ) -> windows::core::Result<()> {
        let total = pts.len().saturating_sub(1);
        if total < 4 {
            return Ok(());
        }
        let [r, g, b] = rgb;
        let brush = solid(rt, r, g, b, 1.0)?;

        // 逐微小弧段平滑步进（chunk_step = 1），圆弧头部渐隐丝滑无折线感
        unsafe {
            for i in 0..total {
                let frac = (i as f32 + 0.5) / total as f32;
                if frac <= start_frac {
                    continue;
                }
                let local_frac = (frac - start_frac) / (1.0 - start_frac).max(1e-4);
                let peak = (peak_frac - start_frac) / (1.0 - start_frac).max(1e-4);

                let (env, width_env) = if local_frac <= peak {
                    let u = clamp01(local_frac / peak.max(1e-4));
                    (u.powf(tail_pow), 0.48 + 0.52 * u.powf(0.45))
                } else {
                    let v = clamp01((1.0 - local_frac) / (1.0 - peak).max(1e-4));
                    let sv = smoothstep(0.0, 1.0, v);
                    (sv.powf(1.20), 0.28 + 0.72 * v.powf(0.55))
                };

                let seg_alpha = (base_alpha * env * energy_gain).min(max_alpha);
                if seg_alpha < 0.003 {
                    continue;
                }
                brush.SetOpacity(seg_alpha);
                let lw = (width * width_env).max(0.35);
                let p0 = pts[i];
                let p1 = pts[i + 1];
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: p0.x + p0.nx * inward_offset,
                        y: p0.y + p0.ny * inward_offset,
                    },
                    D2D_POINT_2F {
                        x: p1.x + p1.nx * inward_offset,
                        y: p1.y + p1.ny * inward_offset,
                    },
                    &brush,
                    lw,
                    Some(&self.stroke_butt_round),
                );
            }
        }
        Ok(())
    }

    /// 用单个 ID2D1PathGeometry + Flat/Bevel 一次性描绘完整裂纹分支，彻底根除拐点圆帽亮珠
    #[allow(clippy::too_many_arguments)]
    fn stroke_crack_polylines(
        &self,
        rt: &ID2D1RenderTarget,
        ox: f32,
        oy: f32,
        polylines: &[CrackPolyline],
        min_order: u8,
        max_order: u8,
        reach: f32,
        brush: &ID2D1SolidColorBrush,
        line_width: f32,
    ) {
        unsafe {
            let Ok(geo) = self.d2d.CreatePathGeometry() else { return };
            let Ok(sink) = geo.Open() else { return };
            let mut has_any = false;

            for pl in polylines {
                if pl.order < min_order || pl.order > max_order || pl.points.len() < 2 {
                    continue;
                }
                if pl.depths[0] >= reach {
                    continue;
                }
                has_any = true;
                sink.BeginFigure(
                    D2D_POINT_2F {
                        x: ox + pl.points[0].x,
                        y: oy + pl.points[0].y,
                    },
                    D2D1_FIGURE_BEGIN_HOLLOW,
                );
                for k in 1..pl.points.len() {
                    let d0 = pl.depths[k - 1];
                    let d1 = pl.depths[k];
                    if d0 >= reach {
                        break;
                    }
                    if d1 <= reach {
                        sink.AddLine(D2D_POINT_2F {
                            x: ox + pl.points[k].x,
                            y: oy + pl.points[k].y,
                        });
                    } else {
                        let frac = clamp01((reach - d0) / (d1 - d0).max(1e-5));
                        sink.AddLine(D2D_POINT_2F {
                            x: ox + lerp(pl.points[k - 1].x, pl.points[k].x, frac),
                            y: oy + lerp(pl.points[k - 1].y, pl.points[k].y, frac),
                        });
                        break;
                    }
                }
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }

            if has_any && sink.Close().is_ok() {
                rt.DrawGeometry(&geo, brush, line_width, Some(&self.stroke_crack_bevel));
            }
        }
    }

    fn draw_lightning_glyph(
        &self,
        rt: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        size: f32,
        brush: &ID2D1SolidColorBrush,
        stroke_w: f32,
    ) -> windows::core::Result<()> {
        let s = size / 24.0;
        let ox = cx - size * 0.5;
        let oy = cy - size * 0.5;
        let pts = [
            (13.0, 2.0),
            (3.0, 14.0),
            (12.0, 14.0),
            (11.0, 22.0),
            (21.0, 10.0),
            (12.0, 10.0),
        ];
        unsafe {
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F { x: ox + pts[0].0 * s, y: oy + pts[0].1 * s },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            for &(px, py) in &pts[1..] {
                sink.AddLine(D2D_POINT_2F { x: ox + px * s, y: oy + py * s });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            rt.DrawGeometry(&geo, brush, stroke_w, Some(&self.stroke_round_miter));
        }
        Ok(())
    }

    fn draw_check_glyph(
        &self,
        rt: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        size: f32,
        brush: &ID2D1SolidColorBrush,
        stroke_w: f32,
    ) -> windows::core::Result<()> {
        let s = size / 24.0;
        let ox = cx - size * 0.5;
        let oy = cy - size * 0.5;
        unsafe {
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F { x: ox + 4.5 * s, y: oy + 12.5 * s },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddLine(D2D_POINT_2F { x: ox + 9.5 * s, y: oy + 17.5 * s });
            sink.AddLine(D2D_POINT_2F { x: ox + 20.0 * s, y: oy + 6.5 * s });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            rt.DrawGeometry(&geo, brush, stroke_w, Some(&self.stroke_round_miter));
        }
        Ok(())
    }

    /// 矢量 280° 顺时针刷新图标（从右下 +40° 顺时针经底→左→顶扫至右上 -40°，圆心严格锁死 cx, cy）
    fn draw_refresh_glyph(
        &self,
        rt: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        r: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> windows::core::Result<()> {
        let a0 = 40.0_f32.to_radians();
        let a1 = (40.0_f32 + 280.0_f32).to_radians();
        let sx = cx + a0.cos() * r;
        let sy = cy + a0.sin() * r;
        let ex = cx + a1.cos() * r;
        let ey = cy + a1.sin() * r;
        unsafe {
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: sx, y: sy }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F { x: ex, y: ey },
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_LARGE,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            // 顺时针箭头尖严格位于终点 (ex, ey)
            sink.BeginFigure(D2D_POINT_2F { x: ex - 2.7, y: ey - 0.1 }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLine(D2D_POINT_2F { x: ex, y: ey });
            sink.AddLine(D2D_POINT_2F { x: ex - 0.1, y: ey - 2.7 });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            rt.DrawGeometry(&geo, brush, 1.3, Some(&self.stroke_round_miter));
        }
        Ok(())
    }

    /// 矢量外链斜箭头 ↗
    fn draw_external_arrow_glyph(
        &self,
        rt: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        unsafe {
            if let Ok(geo) = self.d2d.CreatePathGeometry() {
                if let Ok(sink) = geo.Open() {
                    sink.BeginFigure(D2D_POINT_2F { x: cx - 3.0, y: cy + 3.0 }, D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddLine(D2D_POINT_2F { x: cx + 3.0, y: cy - 3.0 });
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    sink.BeginFigure(D2D_POINT_2F { x: cx - 1.5, y: cy - 3.0 }, D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddLine(D2D_POINT_2F { x: cx + 3.0, y: cy - 3.0 });
                    sink.AddLine(D2D_POINT_2F { x: cx + 3.0, y: cy + 1.5 });
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        rt.DrawGeometry(&geo, brush, 1.25, Some(&self.stroke_round_miter));
                    }
                }
            }
        }
    }

    /// 矢量三柱排行榜小图标（与上方 ⚡ 标题图标形成视觉对齐）
    fn draw_ranking_glyph(&self, rt: &ID2D1RenderTarget, x: f32, y: f32, brush: &ID2D1SolidColorBrush) {
        unsafe {
            let bars = [
                RectF { x, y: y + 4.5, w: 2.3, h: 5.5 },
                RectF { x: x + 3.4, y: y + 1.0, w: 2.3, h: 9.0 },
                RectF { x: x + 6.8, y: y + 3.0, w: 2.3, h: 7.0 },
            ];
            for b in bars {
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: b.to_d2d(), radiusX: 0.8, radiusY: 0.8 },
                    brush,
                );
            }
        }
    }
}

fn sample_track_points(
    card: RectF,
    card_r: f32,
    inset: f32,
    head_u: f32,
    trail_fraction: f32,
    samples: usize,
) -> Vec<PerimeterSample> {
    let mut pts = Vec::with_capacity(samples + 1);
    for s in 0..=samples {
        let frac = s as f32 / samples as f32;
        let u = head_u - trail_fraction * (1.0 - frac);
        let mut p = sample_rounded_rect_perimeter(card.w, card.h, card_r, inset, u);
        p.x += card.x;
        p.y += card.y;
        pts.push(p);
    }
    pts
}

fn ranked_models(models: &[TopModel], sort_by: SortMetric) -> Vec<TopModel> {
    let mut v: Vec<TopModel> = models.iter().filter(|m| m.calls > 0).cloned().collect();
    v.sort_by(|a, b| match sort_by {
        SortMetric::Tokens => b.total_tokens().cmp(&a.total_tokens()),
        SortMetric::Cost => b.cost.partial_cmp(&a.cost).unwrap_or(std::cmp::Ordering::Equal),
        SortMetric::Calls => b.calls.cmp(&a.calls),
    });
    v
}

#[inline]
fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: a.clamp(0.0, 1.0),
    }
}

fn solid(
    rt: &ID2D1RenderTarget,
    r: u8,
    g: u8,
    b: u8,
    a: f32,
) -> windows::core::Result<ID2D1SolidColorBrush> {
    unsafe { rt.CreateSolidColorBrush(&rgba(r, g, b, a), None) }
}

fn linear_brush(
    rt: &ID2D1RenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stops: &[(f32, D2D1_COLOR_F)],
) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let gstops: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(position, color)| D2D1_GRADIENT_STOP { position, color })
        .collect();
    unsafe {
        let coll: ID2D1GradientStopCollection =
            rt.CreateGradientStopCollection(&gstops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: x0, y: y0 },
                endPoint: D2D_POINT_2F { x: x1, y: y1 },
            },
            Some(&D2D1_BRUSH_PROPERTIES {
                opacity: 1.0,
                transform: Matrix3x2::identity(),
            }),
            &coll,
        )
    }
}

fn radial_brush(
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    stops: &[(f32, D2D1_COLOR_F)],
) -> windows::core::Result<ID2D1RadialGradientBrush> {
    radial_brush_gamma(rt, cx, cy, rx, ry, stops, D2D1_GAMMA_2_2)
}

fn radial_brush_gamma(
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    stops: &[(f32, D2D1_COLOR_F)],
    gamma: windows::Win32::Graphics::Direct2D::D2D1_GAMMA,
) -> windows::core::Result<ID2D1RadialGradientBrush> {
    let gstops: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(position, color)| D2D1_GRADIENT_STOP { position, color })
        .collect();
    unsafe {
        let coll: ID2D1GradientStopCollection =
            rt.CreateGradientStopCollection(&gstops, gamma, D2D1_EXTEND_MODE_CLAMP)?;
        rt.CreateRadialGradientBrush(
            &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: D2D_POINT_2F { x: cx, y: cy },
                gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                radiusX: rx.max(1.0),
                radiusY: ry.max(1.0),
            },
            Some(&D2D1_BRUSH_PROPERTIES {
                opacity: 1.0,
                transform: Matrix3x2::identity(),
            }),
            &coll,
        )
    }
}

fn fill_and_stroke_pill(
    rt: &ID2D1RenderTarget,
    rect: RectF,
    bg: &ID2D1SolidColorBrush,
    border: &ID2D1SolidColorBrush,
) {
    let rad = rect.h * 0.5;
    let rr = D2D1_ROUNDED_RECT {
        rect: rect.to_d2d(),
        radiusX: rad,
        radiusY: rad,
    };
    unsafe {
        rt.FillRoundedRectangle(&rr, bg);
        rt.DrawRoundedRectangle(&rr, border, 1.0, None);
    }
}

fn draw_text(
    rt: &ID2D1RenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: RectF,
    brush: &ID2D1SolidColorBrush,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        rt.DrawText(
            &wide,
            fmt,
            &rect.to_d2d(),
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn draw_text_aligned(
    rt: &ID2D1RenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: RectF,
    brush: &ID2D1SolidColorBrush,
    align: DWRITE_TEXT_ALIGNMENT,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let prev = fmt.GetTextAlignment();
        let _ = fmt.SetTextAlignment(align);
        rt.DrawText(
            &wide,
            fmt,
            &rect.to_d2d(),
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        let _ = fmt.SetTextAlignment(prev);
    }
}

pub fn save_bgra_png(
    path: &Path,
    pw: u32,
    ph: u32,
    bgra: &[u8],
    backdrop_rgb: Option<[u8; 3]>,
) -> Result<(), String> {
    let mut rgba_out = vec![0u8; (pw * ph * 4) as usize];
    for i in (0..rgba_out.len()).step_by(4) {
        let pb = bgra[i] as f32;
        let pg = bgra[i + 1] as f32;
        let pr = bgra[i + 2] as f32;
        let a = bgra[i + 3] as f32;
        if let Some([br, bg, bb]) = backdrop_rgb {
            let inv = 1.0 - a / 255.0;
            rgba_out[i] = (pr + br as f32 * inv).clamp(0.0, 255.0) as u8;
            rgba_out[i + 1] = (pg + bg as f32 * inv).clamp(0.0, 255.0) as u8;
            rgba_out[i + 2] = (pb + bb as f32 * inv).clamp(0.0, 255.0) as u8;
            rgba_out[i + 3] = 255;
        } else if a > 0.5 {
            let s = 255.0 / a;
            rgba_out[i] = (pr * s).clamp(0.0, 255.0) as u8;
            rgba_out[i + 1] = (pg * s).clamp(0.0, 255.0) as u8;
            rgba_out[i + 2] = (pb * s).clamp(0.0, 255.0) as u8;
            rgba_out[i + 3] = a as u8;
        }
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(BufWriter::new(file), pw, ph);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgba_out).map_err(|e| e.to_string())?;
    Ok(())
}

/// 生成 5 组覆盖全 UI 态（含多 Provider 叠放、生成中+等待 Harness、Subagent、完整模型排名）的验收截图
pub fn render_verification_screenshots(
    out_dir: &Path,
    overview: &OverviewSnapshot,
    live_sessions: &[LiveSession],
) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut renderer = NativeRenderer::new().map_err(|e| e.to_string())?;
    let dpi = 1.5_f32;
    let now_ms = crate::types::now_epoch_ms();

    let mut active_providers: Vec<String> = Vec::new();
    for s in live_sessions {
        if !active_providers.contains(&s.provider) {
            active_providers.push(s.provider.clone());
        }
    }
    for fallback in ["antigravity", "dsh", "claude"] {
        if active_providers.len() >= 3 {
            break;
        }
        if !active_providers.iter().any(|p| p == fallback) {
            active_providers.push(fallback.to_string());
        }
    }

    let mut sample_sessions: Vec<LiveSession> = live_sessions.to_vec();
    let has_gen = sample_sessions
        .iter()
        .any(|s| now_ms - s.last_activity_ms <= 8_000);
    if !has_gen {
        sample_sessions.insert(
            0,
            LiveSession {
                id: "verify-gen-1".into(),
                provider: "antigravity".into(),
                project: "CodeBurn".into(),
                branch: Some("main".into()),
                model: Some("Gemini 4 Helium".into()),
                context_tokens: Some(420_000),
                context_window: Some(1_000_000),
                last_activity_ms: now_ms - 1000,
                idle_seconds: 1,
                subagent_count: Some(2),
                tokens_per_second: Some(168.0),
                ..Default::default()
            },
        );
    }

    let mut effective_overview = overview.clone();
    if effective_overview.models.len() < 4 {
        effective_overview.models = vec![
            TopModel {
                name: "gemini-4-neon-xhigh".into(),
                calls: 248,
                cost: 13.42,
                input_tokens: 2_840_000,
                output_tokens: 462_000,
                cache_read_tokens: 68_500_000,
                cache_write_tokens: 0,
            },
            TopModel {
                name: "Gemini 4 Helium".into(),
                calls: 64,
                cost: 2.38,
                input_tokens: 620_000,
                output_tokens: 118_000,
                cache_read_tokens: 14_200_000,
                cache_write_tokens: 0,
            },
            TopModel {
                name: "claude-sonnet-4-6".into(),
                calls: 19,
                cost: 1.15,
                input_tokens: 180_000,
                output_tokens: 42_000,
                cache_read_tokens: 6_800_000,
                cache_write_tokens: 0,
            },
            TopModel {
                name: "deepseek-v3.2".into(),
                calls: 8,
                cost: 0.40,
                input_tokens: 95_000,
                output_tokens: 24_000,
                cache_read_tokens: 2_400_000,
                cache_write_tokens: 0,
            },
        ];
    }

    let mut rank_ups = HashSet::new();
    if let Some(second) = effective_overview.models.get(1) {
        rank_ups.insert(second.name.clone());
    }
    let empty_set = HashSet::new();
    let mut buf = Vec::new();
    let mut saved = Vec::new();

    let cases: &[(&str, bool, f64, f32, f32, OpenDropdown, HitAction, bool)] = &[
        ("01_pill_idle.png", false, 0.0, 0.0, 0.0, OpenDropdown::None, HitAction::None, false),
        ("02_pill_90tps.png", false, 90.0, 0.96, 0.35, OpenDropdown::None, HitAction::None, false),
        ("03_pill_680tps_lightning.png", false, 680.0, 0.22, 0.0, OpenDropdown::None, HitAction::None, false),
        ("04_panel_90tps.png", true, 90.0, 0.14, 0.0, OpenDropdown::None, HitAction::None, false),
        ("05_panel_680tps_lightning.png", true, 680.0, 0.35, 0.0, OpenDropdown::None, HitAction::None, false),
        (
            "06_panel_dropdown_open.png",
            true,
            90.0,
            0.14,
            0.0,
            OpenDropdown::Cadence,
            HitAction::DropdownItem(1),
            false,
        ),
        (
            "07_panel_update_available.png",
            true,
            90.0,
            0.14,
            0.0,
            OpenDropdown::None,
            HitAction::None,
            true,
        ),
    ];

    for &(fname, expanded, tps, phase, carousel_pos, open_dropdown, hovered_action, show_update) in cases {
        let (sw, sh, cr) = if expanded {
            (PANEL_W, PANEL_H, PANEL_RADIUS)
        } else {
            (PILL_W, PILL_H, PILL_RADIUS)
        };
        let mut sim = AuraSimState::new(2026);
        sim.seed_for_snapshot(tps, phase, sw, sh, cr);
        let upd_state = if show_update {
            UpdateStatus::Available {
                version: "1.1.0".into(),
                url: "https://codeburn-releases.run.app/downloads/CodeBurn-Setup-1.1.0.exe".into(),
                sha256: String::new(),
                size: 5_700_000,
                notes: "自动更新预览".into(),
            }
        } else {
            UpdateStatus::Idle
        };
        let input = RenderInput {
            surface_w: sw,
            surface_h: sh,
            dpi_scale: dpi,
            card_x: 0.0,
            card_y: 0.0,
            card_w: sw,
            card_h: sh,
            card_r: cr,
            pill_opacity: if expanded { 0.0 } else { 1.0 },
            panel_opacity: if expanded { 1.0 } else { 0.0 },
            now_ms,
            period: Period::Today,
            cadence_ms: 500,
            sort_by: SortMetric::Calls,
            overview: &effective_overview,
            live_sessions: &sample_sessions,
            active_providers: &active_providers,
            carousel_pos,
            effective_tps: tps,
            is_demo_speed: tps > 0.0,
            generating_count: if tps > 0.0 { 1 } else { 0 },
            syncing: false,
            loading: false,
            refreshing_pricing: false,
            opening_web: false,
            pricing_notice: None,
            update_status: &upd_state,
            update_notice: None,
            error_msg: None,
            bumped_models: &empty_set,
            rank_ups: &rank_ups,
            harness_scroll: 0.0,
            model_scroll: 0.0,
            open_dropdown,
            hovered_action,
            aura: &sim,
        };
        let (pw, ph) = renderer.render_into_bgra(&input, &mut buf).map_err(|e| e.to_string())?;
        let p = out_dir.join(fname);
        save_bgra_png(&p, pw, ph, &buf, Some([240, 244, 248]))?;
        saved.push(p.display().to_string());
    }
    Ok(saved)
}

/// 胶囊体 Harness 3D 环绕轮播的单个槽位投影结果（卡片始终正对用户，仅近大远小与层级压暗）
#[derive(Debug, Clone, Copy)]
pub(crate) struct CarouselSlot3D {
    pub dx: f32,
    pub dy: f32,
    pub scale: f32,
    pub depth: f32,
    pub alpha: f32,
    pub shade: f32,
    pub rim_alpha: f32,
}

/// 将第 `idx` 个活跃 Harness 映射到 3D 轨道环绕槽位：卡片保持 1:1 正面朝向用户，
/// 通过近大远小等比缩放、纵深压暗与绘制层级传达立体景深，并在 `±total/2` 接缝处连续无跳变。
pub(crate) fn compute_carousel_3d_slot(
    idx: usize,
    carousel_pos: f32,
    total: usize,
) -> CarouselSlot3D {
    if total <= 1 {
        return CarouselSlot3D {
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            depth: 1.0,
            alpha: 1.0,
            shade: 0.0,
            rim_alpha: 0.24,
        };
    }

    let n = total as f32;
    let mut rel = (idx as f32 - carousel_pos).rem_euclid(n);
    if rel >= n * 0.5 {
        rel -= n;
    }
    let theta = (rel / n) * std::f32::consts::TAU;
    let sin_t = theta.sin();
    let cos_t = theta.cos();
    let depth = (cos_t + 1.0) * 0.5;
    let back = 1.0 - depth;

    // N=2 叠加仅依赖 cos_t 的连续偏置：静止时后方图标自然在右侧露角，跨 ±π 环绕零跳变
    let (radius, peek_x, front_bias) = if total == 2 {
        (11.2_f32, 8.8 * back * back * back, -2.0 * depth * depth)
    } else {
        (11.6_f32, 0.0, 0.0)
    };
    let dx = radius * sin_t + peek_x + front_bias;
    let dy = -1.6 * back;

    // 卡片始终正对用户（等比近大远小，不做 Y 轴压扁或斜切）
    let scale = lerp(0.66, 1.0, depth);

    let alpha = match total {
        2 => lerp(0.82, 1.0, depth.powf(0.70)),
        3 => lerp(0.62, 1.0, depth.powf(0.70)),
        _ => lerp(0.28, 1.0, depth.powf(0.85)),
    };
    // 压暗低层级后方图标，强化前后景层次感
    let shade = back.powf(0.85) * if total == 2 { 0.42 } else { 0.50 };
    let rim_alpha = clamp01((depth - 0.72) / 0.28) * 0.32;

    CarouselSlot3D {
        dx,
        dy,
        scale,
        depth,
        alpha,
        shade,
        rim_alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropdown_hit_test_blocks_clickthrough_and_selects_items() {
        let mut map = HitMap::default();
        map.period_btn = RectF { x: 200.0, y: 50.0, w: 54.0, h: 23.0 };
        map.cadence_btn = RectF { x: 260.0, y: 50.0, w: 62.0, h: 23.0 };
        map.sort_calls = RectF { x: 210.0, y: 110.0, w: 48.0, h: 22.0 };
        map.dropdown_rect = Some(RectF { x: 180.0, y: 78.0, w: 142.0, h: 120.0 });
        map.dropdown_items = vec![
            RectF { x: 185.0, y: 83.0, w: 132.0, h: 28.0 },
            RectF { x: 185.0, y: 113.0, w: 132.0, h: 28.0 },
        ];

        assert_eq!(map.hit_test(220.0, 120.0), HitAction::DropdownItem(1));
        assert_eq!(map.hit_test(182.0, 80.0), HitAction::DropdownBody);
        assert_eq!(map.hit_test(215.0, 60.0), HitAction::PeriodSelect);
        assert_eq!(map.hit_test(280.0, 60.0), HitAction::CadenceSelect);
        assert_eq!(map.hit_test(50.0, 300.0), HitAction::DropdownDismiss);
    }

    #[test]
    fn carousel_3d_slot_is_continuous_and_within_pill_bounds() {
        // 单 Harness 居中且 1:1 原尺寸无压暗
        let s1 = compute_carousel_3d_slot(0, 0.0, 1);
        assert!(
            s1.dx.abs() < 1e-4
                && (s1.scale - 1.0).abs() < 1e-4
                && (s1.depth - 1.0).abs() < 1e-4
                && s1.shade < 1e-4
        );

        // N=2 跨 ±π 接缝完全连续无跳变，且静止时后方图标右侧清晰露角、缩小并压暗
        let left_seam = compute_carousel_3d_slot(1, -0.0001, 2);
        let right_seam = compute_carousel_3d_slot(1, 0.0001, 2);
        assert!((left_seam.dx - right_seam.dx).abs() < 0.02);
        assert!((left_seam.scale - right_seam.scale).abs() < 0.01);
        assert!(left_seam.dx > 8.0 && left_seam.scale < 0.70 && left_seam.shade > 0.35);

        // N=3 左右对称、低层级严格更小更暗，且所有相位均不越出 48 DIP 胶囊边界（半宽 24 DIP）
        let front3 = compute_carousel_3d_slot(0, 0.0, 3);
        let left3 = compute_carousel_3d_slot(2, 0.0, 3);
        let right3 = compute_carousel_3d_slot(1, 0.0, 3);
        assert!((left3.dx + right3.dx).abs() < 1e-3);
        assert!((left3.scale - right3.scale).abs() < 1e-3);
        assert!(left3.scale < front3.scale && left3.shade > front3.shade + 0.30);

        for total in 2..=5 {
            for step in 0..40 {
                let pos = (step as f32) * 0.13;
                for idx in 0..total {
                    let s = compute_carousel_3d_slot(idx, pos, total);
                    let edge = s.dx.abs() + 10.5 * s.scale;
                    assert!(
                        edge < 22.0,
                        "total={total} pos={pos} idx={idx} edge={edge} exceeds pill half-width"
                    );
                }
            }
        }
    }

    #[test]
    fn morph_frames_with_update_available_never_panic() {
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        let _com_guard = ComGuard(com_ok);

        let mut renderer = NativeRenderer::new().expect("renderer");
        let sim = AuraSimState::new(42);
        let overview = OverviewSnapshot::default();
        let sessions = Vec::new();
        let providers = vec!["antigravity".to_string(), "dsh".to_string()];
        let empty_set = HashSet::new();
        let upd_state = UpdateStatus::Available {
            version: "1.0.11".into(),
            url: "https://github.com/hcb1135/codeburn-live/releases/download/v1.0.11/CodeBurn-Setup-1.0.11.exe".into(),
            sha256: String::new(),
            size: 5_700_000,
            notes: "test".into(),
        };
        let mut buf = Vec::new();

        // 覆盖整个胶囊 -> 面板展开过渡宽度（尤其是 220..236 DIP 窄过渡帧，防止 footer clamp min > max 闪退）
        for step in 0..=40 {
            let t = step as f32 / 40.0;
            let card_w = lerp(PILL_W, PANEL_W, t);
            let card_h = lerp(PILL_H, PANEL_H, t);
            let card_r = lerp(PILL_RADIUS, PANEL_RADIUS, t);
            let inp = RenderInput {
                surface_w: PANEL_W,
                surface_h: PANEL_H,
                dpi_scale: 1.25,
                card_x: PANEL_W - card_w,
                card_y: 0.0,
                card_w,
                card_h,
                card_r,
                pill_opacity: clamp01(1.0 - t * 2.6),
                panel_opacity: clamp01((t - 0.35) / 0.65),
                now_ms: crate::types::now_epoch_ms(),
                period: Period::Today,
                cadence_ms: 500,
                sort_by: SortMetric::Calls,
                overview: &overview,
                live_sessions: &sessions,
                active_providers: &providers,
                carousel_pos: 0.0,
                effective_tps: 0.0,
                is_demo_speed: false,
                generating_count: 0,
                syncing: false,
                loading: false,
                refreshing_pricing: false,
                opening_web: false,
                pricing_notice: None,
                update_status: &upd_state,
                update_notice: None,
                error_msg: None,
                bumped_models: &empty_set,
                rank_ups: &empty_set,
                harness_scroll: 0.0,
                model_scroll: 0.0,
                open_dropdown: OpenDropdown::None,
                hovered_action: HitAction::None,
                aura: &sim,
            };
            renderer
                .render_into_bgra(&inp, &mut buf)
                .unwrap_or_else(|e| panic!("morph step={step} card_w={card_w} failed: {e}"));
        }
    }
}
