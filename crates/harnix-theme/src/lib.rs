//! Harnix 界面主题令牌与布局尺度定义。
//!
//! 本 crate 不依赖任何 UI 框架，供桌面壳、后续 Web 端与测试共享统一视觉参数。

/// 线性化前的 0.0..=1.0 RGBA 颜色值。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    /// 从 RGB 三字节构造不透明颜色。
    pub const fn from_rgb_u8(r: u8, g: u8, b: u8) -> Self {
        Self::from_rgba_u8(r, g, b, 255)
    }

    /// 从 RGBA 四字节构造颜色。
    pub const fn from_rgba_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    /// 替换透明通道（0.0..=1.0）。
    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// 导出 `[r, g, b, a]` 数组形式。
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// 支持的主题外观。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeKind {
    #[default]
    Dark,
    Light,
}

impl ThemeKind {
    /// 在深浅两套主题之间切换。
    pub const fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    /// 返回界面展示用的简短标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceTokens {
    pub canvas: Rgba,
    pub panel: Rgba,
    pub elevated: Rgba,
    pub overlay: Rgba,
    pub fold: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderTokens {
    pub subtle: Rgba,
    pub strong: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextTokens {
    pub primary: Rgba,
    pub secondary: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub remote: Rgba,
    pub advisor: Rgba,
    pub danger: Rgba,
    pub safe: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActionTokens {
    pub primary: Rgba,
    pub primary_hover: Rgba,
    pub danger: Rgba,
    pub danger_hover: Rgba,
    pub brand: Rgba,
    pub brand_bg: Rgba,
    pub brand_border: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SignalTokens {
    pub accent_primary: Rgba,
    pub remote: Rgba,
    pub advisor: Rgba,
    pub danger: Rgba,
    pub safe: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyntaxTokens {
    pub keyword: Rgba,
    pub type_name: Rgba,
    pub function: Rgba,
    pub string: Rgba,
    pub comment: Rgba,
    pub number: Rgba,
    pub macro_name: Rgba,
    pub operator: Rgba,
    pub heading: Rgba,
}

/// 整套颜色令牌。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorTokens {
    pub surface: SurfaceTokens,
    pub border: BorderTokens,
    pub text: TextTokens,
    pub signal: SignalTokens,
    pub action: ActionTokens,
    pub syntax: SyntaxTokens,
}

/// 字号与行高尺度（逻辑像素 px）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypographyScale {
    pub ui_xs: f32,
    pub ui_sm: f32,
    pub ui_base: f32,
    pub ui_title: f32,
    pub code_size: f32,
    pub code_line_height: f32,
    pub body_line_height: f32,
}

impl Default for TypographyScale {
    fn default() -> Self {
        Self {
            ui_xs: 11.0,
            ui_sm: 12.0,
            ui_base: 13.0,
            ui_title: 14.0,
            code_size: 13.0,
            code_line_height: 22.0,
            body_line_height: 23.0,
        }
    }
}

/// 布局尺寸、拖拽边界、圆角与间距常量（逻辑像素 px）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutMetrics {
    pub left_rail_default: f32,
    pub left_rail_min: f32,
    pub left_rail_max: f32,
    pub drawer_default: f32,
    pub drawer_min: f32,
    pub drawer_max: f32,
    pub topbar_height: f32,
    pub statusbar_height: f32,
    pub splitter_hit_width: f32,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_pill: f32,
    pub padding_xs: f32,
    pub padding_sm: f32,
    pub padding_md: f32,
    pub padding_lg: f32,
}

impl Default for LayoutMetrics {
    fn default() -> Self {
        Self {
            left_rail_default: 220.0,
            left_rail_min: 170.0,
            left_rail_max: 340.0,
            drawer_default: 512.0,
            drawer_min: 320.0,
            drawer_max: 860.0,
            topbar_height: 46.0,
            statusbar_height: 24.0,
            splitter_hit_width: 5.0,
            radius_sm: 8.0,
            radius_md: 12.0,
            radius_lg: 16.0,
            radius_pill: 999.0,
            padding_xs: 4.0,
            padding_sm: 8.0,
            padding_md: 12.0,
            padding_lg: 16.0,
        }
    }
}

/// 完整的界面主题配置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    pub kind: ThemeKind,
    pub colors: ColorTokens,
    pub typography: TypographyScale,
    pub layout: LayoutMetrics,
}

impl ThemeTokens {
    /// 根据主题类型返回对应令牌。
    pub fn for_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Dark => Self::dark(),
            ThemeKind::Light => Self::light(),
        }
    }

    /// 默认深色主题（与设计稿 v3 一致）。
    pub fn dark() -> Self {
        Self {
            kind: ThemeKind::Dark,
            colors: ColorTokens {
                surface: SurfaceTokens {
                    canvas: Rgba::from_rgb_u8(0x16, 0x16, 0x16),
                    panel: Rgba::from_rgb_u8(0x1C, 0x1C, 0x1C),
                    elevated: Rgba::from_rgb_u8(0x2A, 0x2A, 0x2A),
                    overlay: Rgba::from_rgb_u8(0x2C, 0x2C, 0x2C),
                    fold: Rgba::from_rgb_u8(0x19, 0x19, 0x19),
                },
                border: BorderTokens {
                    subtle: Rgba::from_rgb_u8(0x2E, 0x2E, 0x2E),
                    strong: Rgba::from_rgb_u8(0x40, 0x40, 0x40),
                },
                text: TextTokens {
                    primary: Rgba::from_rgb_u8(0xF3, 0xF3, 0xF2),
                    secondary: Rgba::from_rgb_u8(0xB8, 0xB8, 0xB6),
                    muted: Rgba::from_rgb_u8(0x9A, 0x9A, 0x98),
                    accent: Rgba::from_rgb_u8(0x3D, 0x8B, 0xF6),
                    remote: Rgba::from_rgb_u8(0x7C, 0xC7, 0xBE),
                    advisor: Rgba::from_rgb_u8(0xF0, 0xB4, 0x5B),
                    danger: Rgba::from_rgb_u8(0xF2, 0x6D, 0x6D),
                    safe: Rgba::from_rgb_u8(0x4A, 0xDE, 0x80),
                },
                action: ActionTokens {
                    primary: Rgba::from_rgb_u8(0x25, 0x63, 0xEB),
                    primary_hover: Rgba::from_rgb_u8(0x1D, 0x4E, 0xD8),
                    danger: Rgba::from_rgb_u8(0xC9, 0x3B, 0x39),
                    danger_hover: Rgba::from_rgb_u8(0xB4, 0x32, 0x30),
                    brand: Rgba::from_rgb_u8(0x8A, 0xB4, 0xFF),
                    brand_bg: Rgba::from_rgb_u8(0x17, 0x23, 0x34),
                    brand_border: Rgba::from_rgb_u8(0x2D, 0x4B, 0x72),
                },
                signal: SignalTokens {
                    accent_primary: Rgba::from_rgb_u8(0x3D, 0x8B, 0xF6),
                    remote: Rgba::from_rgb_u8(0x7C, 0xC7, 0xBE),
                    advisor: Rgba::from_rgb_u8(0xF0, 0xB4, 0x5B),
                    danger: Rgba::from_rgb_u8(0xF2, 0x6D, 0x6D),
                    safe: Rgba::from_rgb_u8(0x4A, 0xDE, 0x80),
                },
                syntax: SyntaxTokens {
                    keyword: Rgba::from_rgb_u8(0x7A, 0xA2, 0xF7),
                    type_name: Rgba::from_rgb_u8(0x5E, 0xC8, 0xB8),
                    function: Rgba::from_rgb_u8(0xBB, 0x9A, 0xF7),
                    string: Rgba::from_rgb_u8(0x9E, 0xCE, 0x6A),
                    comment: Rgba::from_rgb_u8(0x7C, 0x87, 0x9B),
                    number: Rgba::from_rgb_u8(0xF0, 0xB4, 0x5B),
                    macro_name: Rgba::from_rgb_u8(0x5E, 0xC8, 0xB8),
                    operator: Rgba::from_rgb_u8(0x9A, 0x9A, 0x98),
                    heading: Rgba::from_rgb_u8(0xF3, 0xF3, 0xF2),
                },
            },
            typography: TypographyScale::default(),
            layout: LayoutMetrics::default(),
        }
    }

    /// 仅覆盖语义强调文字颜色（`colors.text.accent`），其余令牌保持不变且可随时恢复默认。
    pub fn with_plugin_accent(mut self, accent: Rgba) -> Self {
        self.colors.text.accent = accent;
        self
    }

    /// 浅色主题（与设计稿 v3 一致）。
    pub fn light() -> Self {
        Self {
            kind: ThemeKind::Light,
            colors: ColorTokens {
                surface: SurfaceTokens {
                    canvas: Rgba::from_rgb_u8(0xF6, 0xF6, 0xF4),
                    panel: Rgba::from_rgb_u8(0xFF, 0xFF, 0xFF),
                    elevated: Rgba::from_rgb_u8(0xF0, 0xF0, 0xEE),
                    overlay: Rgba::from_rgb_u8(0xE7, 0xE7, 0xE4),
                    fold: Rgba::from_rgb_u8(0xF1, 0xF1, 0xEF),
                },
                border: BorderTokens {
                    subtle: Rgba::from_rgb_u8(0xE4, 0xE4, 0xE0),
                    strong: Rgba::from_rgb_u8(0xCF, 0xCF, 0xCA),
                },
                text: TextTokens {
                    primary: Rgba::from_rgb_u8(0x1F, 0x1F, 0x1E),
                    secondary: Rgba::from_rgb_u8(0x55, 0x55, 0x52),
                    muted: Rgba::from_rgb_u8(0x68, 0x68, 0x64),
                    accent: Rgba::from_rgb_u8(0x25, 0x63, 0xEB),
                    remote: Rgba::from_rgb_u8(0x0B, 0x7A, 0x70),
                    advisor: Rgba::from_rgb_u8(0xB4, 0x53, 0x09),
                    danger: Rgba::from_rgb_u8(0xDC, 0x26, 0x26),
                    safe: Rgba::from_rgb_u8(0x16, 0x80, 0x3D),
                },
                action: ActionTokens {
                    primary: Rgba::from_rgb_u8(0x25, 0x63, 0xEB),
                    primary_hover: Rgba::from_rgb_u8(0x1D, 0x4E, 0xD8),
                    danger: Rgba::from_rgb_u8(0xDC, 0x26, 0x26),
                    danger_hover: Rgba::from_rgb_u8(0xB9, 0x1C, 0x1C),
                    brand: Rgba::from_rgb_u8(0x25, 0x63, 0xEB),
                    brand_bg: Rgba::from_rgb_u8(0xEF, 0xF4, 0xFF),
                    brand_border: Rgba::from_rgb_u8(0xC7, 0xD9, 0xFB),
                },
                signal: SignalTokens {
                    accent_primary: Rgba::from_rgb_u8(0x25, 0x63, 0xEB),
                    remote: Rgba::from_rgb_u8(0x0B, 0x7A, 0x70),
                    advisor: Rgba::from_rgb_u8(0xB4, 0x53, 0x09),
                    danger: Rgba::from_rgb_u8(0xDC, 0x26, 0x26),
                    safe: Rgba::from_rgb_u8(0x16, 0xA3, 0x4A),
                },
                syntax: SyntaxTokens {
                    keyword: Rgba::from_rgb_u8(0x1D, 0x4E, 0xD8),
                    type_name: Rgba::from_rgb_u8(0x0F, 0x76, 0x6E),
                    function: Rgba::from_rgb_u8(0x6D, 0x28, 0xD9),
                    string: Rgba::from_rgb_u8(0x16, 0x65, 0x34),
                    comment: Rgba::from_rgb_u8(0x5F, 0x6A, 0x7C),
                    number: Rgba::from_rgb_u8(0x92, 0x40, 0x0E),
                    macro_name: Rgba::from_rgb_u8(0x0F, 0x76, 0x6E),
                    operator: Rgba::from_rgb_u8(0x55, 0x60, 0x70),
                    heading: Rgba::from_rgb_u8(0x18, 0x1B, 0x22),
                },
            },
            typography: TypographyScale::default(),
            layout: LayoutMetrics::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: Rgba) -> f32 {
        let channel = |value: f32| {
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
    }

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let (hi, lo) = if luminance(a) >= luminance(b) {
            (luminance(a), luminance(b))
        } else {
            (luminance(b), luminance(a))
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn text_and_filled_action_tokens_keep_aa_contrast() {
        let white = Rgba::from_rgb_u8(0xFF, 0xFF, 0xFF);
        for theme in [ThemeTokens::dark(), ThemeTokens::light()] {
            for action in [
                theme.colors.action.primary,
                theme.colors.action.primary_hover,
                theme.colors.action.danger,
                theme.colors.action.danger_hover,
            ] {
                assert!(
                    contrast(white, action) >= 4.5,
                    "{:?} 主题的白字操作按钮对比度不足: {:.2}",
                    theme.kind,
                    contrast(white, action)
                );
            }
            for surface in [
                theme.colors.surface.canvas,
                theme.colors.surface.panel,
                theme.colors.surface.elevated,
                theme.colors.surface.overlay,
                theme.colors.surface.fold,
            ] {
                assert!(
                    contrast(theme.colors.text.muted, surface) >= 4.5,
                    "{:?} 主题的弱化文字对比度不足: {:.2}",
                    theme.kind,
                    contrast(theme.colors.text.muted, surface)
                );
            }
        }
    }

    #[test]
    fn dark_and_light_tokens_match_ui_spec() {
        let dark = ThemeTokens::dark();
        assert_eq!(dark.kind, ThemeKind::Dark);
        assert_eq!(
            dark.colors.surface.canvas,
            Rgba::from_rgb_u8(0x16, 0x16, 0x16)
        );
        assert_eq!(
            dark.colors.surface.panel,
            Rgba::from_rgb_u8(0x1C, 0x1C, 0x1C)
        );
        assert_eq!(
            dark.colors.surface.elevated,
            Rgba::from_rgb_u8(0x2A, 0x2A, 0x2A)
        );
        assert_eq!(
            dark.colors.signal.accent_primary,
            Rgba::from_rgb_u8(0x3D, 0x8B, 0xF6)
        );

        let light = ThemeTokens::light();
        assert_eq!(light.kind, ThemeKind::Light);
        assert_eq!(
            light.colors.surface.canvas,
            Rgba::from_rgb_u8(0xF6, 0xF6, 0xF4)
        );
        assert_eq!(
            light.colors.surface.panel,
            Rgba::from_rgb_u8(0xFF, 0xFF, 0xFF)
        );
        assert_eq!(
            light.colors.signal.accent_primary,
            Rgba::from_rgb_u8(0x25, 0x63, 0xEB)
        );
        assert_ne!(dark.colors.syntax.keyword, dark.colors.syntax.string);
        assert_ne!(light.colors.syntax.keyword, light.colors.syntax.string);
    }

    #[test]
    fn layout_bounds_and_typography_invariants_hold() {
        let theme = ThemeTokens::for_kind(ThemeKind::Dark);
        assert!(theme.layout.left_rail_min < theme.layout.left_rail_default);
        assert!(theme.layout.left_rail_default < theme.layout.left_rail_max);
        assert!(theme.layout.drawer_min < theme.layout.drawer_default);
        assert!(theme.layout.drawer_default < theme.layout.drawer_max);
        assert_eq!(theme.layout.statusbar_height, 24.0);
        assert_eq!(theme.typography.code_line_height, 22.0);
        assert_eq!(theme.layout.radius_sm, 8.0);
        assert_eq!(theme.layout.radius_md, 12.0);
        assert_eq!(theme.layout.radius_lg, 16.0);
        assert_eq!(theme.layout.radius_pill, 999.0);
    }

    #[test]
    fn theme_toggle_switches_between_dark_and_light() {
        assert_eq!(ThemeKind::Dark.toggle(), ThemeKind::Light);
        assert_eq!(ThemeKind::Light.toggle(), ThemeKind::Dark);
    }

    #[test]
    fn restore_accent() {
        let accent = Rgba::from_rgba_u8(245, 158, 11, 255);
        for kind in [ThemeKind::Dark, ThemeKind::Light] {
            let base = ThemeTokens::for_kind(kind);
            let tinted = base.with_plugin_accent(accent);
            assert_eq!(tinted.colors.text.accent, accent);
            // 仅修改 colors.text.accent，其余表面与文字令牌保持不变
            assert_eq!(tinted.colors.surface, base.colors.surface);
            assert_eq!(tinted.colors.border, base.colors.border);
            assert_eq!(tinted.colors.text.primary, base.colors.text.primary);
            assert_eq!(tinted.colors.signal, base.colors.signal);

            let restored = ThemeTokens::for_kind(kind);
            assert_eq!(restored, base);
        }
    }
}
