use ratatui::style::Color;

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub base: Color,
    pub text: Color,
    pub subtle: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub highlight: Color,
    pub surface: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

impl Theme {
    pub fn by_name(name: &str) -> Theme {
        match name {
            "catppuccin-latte" => Theme {
                base: rgb(0xef, 0xf1, 0xf5),
                text: rgb(0x4c, 0x4f, 0x69),
                subtle: rgb(0x9c, 0xa0, 0xb0),
                accent: rgb(0x1e, 0x66, 0xf5),
                ok: rgb(0x40, 0xa0, 0x2b),
                warn: rgb(0xdf, 0x8e, 0x1d),
                err: rgb(0xd2, 0x0f, 0x39),
                highlight: rgb(0x88, 0x39, 0xef),
                surface: rgb(0xcc, 0xd0, 0xda),
            },
            "gentoo" => Theme {
                base: rgb(0x2b, 0x25, 0x4a),
                text: rgb(0xf4, 0xf1, 0xff),
                subtle: rgb(0xa8, 0x9f, 0xd0),
                accent: rgb(0x9b, 0x8a, 0xe6),
                ok: rgb(0xb8, 0xe6, 0xc1),
                warn: rgb(0xf3, 0xd9, 0x8b),
                err: rgb(0xf0, 0x8f, 0xa6),
                highlight: rgb(0xff, 0xff, 0xff),
                surface: rgb(0x3d, 0x35, 0x66),
            },
            "mono" => Theme {
                base: Color::Reset,
                text: Color::Reset,
                subtle: Color::DarkGray,
                accent: Color::White,
                ok: Color::White,
                warn: Color::White,
                err: Color::White,
                highlight: Color::White,
                surface: Color::DarkGray,
            },
            _ => Theme {
                base: rgb(0x1e, 0x1e, 0x2e),
                text: rgb(0xcd, 0xd6, 0xf4),
                subtle: rgb(0x6c, 0x70, 0x86),
                accent: rgb(0x89, 0xb4, 0xfa),
                ok: rgb(0xa6, 0xe3, 0xa1),
                warn: rgb(0xf9, 0xe2, 0xaf),
                err: rgb(0xf3, 0x8b, 0xa8),
                highlight: rgb(0xcb, 0xa6, 0xf7),
                surface: rgb(0x31, 0x32, 0x44),
            },
        }
    }
}

/// Named color slots only, never code: `accent = "#89b4fa"` or a basic color name.
pub fn parse_color(v: &str) -> Option<Color> {
    let t = v.trim().to_lowercase();
    if let Some(h) = t.strip_prefix('#') {
        if h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) {
            let n = u32::from_str_radix(h, 16).ok()?;
            return Some(rgb((n >> 16) as u8, (n >> 8) as u8, n as u8));
        }
        return None;
    }
    Some(match t.as_str() {
        "black" => Color::Black, "red" => Color::Red, "green" => Color::Green, "yellow" => Color::Yellow,
        "blue" => Color::Blue, "magenta" => Color::Magenta, "cyan" => Color::Cyan, "white" => Color::White,
        "gray" | "grey" => Color::Gray, "darkgray" => Color::DarkGray, "reset" => Color::Reset,
        _ => return None,
    })
}

impl Theme {
    /// Overlay of named slots on the default theme; unknown keys or bad colors are errors.
    pub fn from_toml(text: &str) -> Result<Theme, String> {
        let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut t = Theme::by_name("catppuccin-mocha");
        for (k, v) in table {
            let s = v.as_str().ok_or_else(|| format!("{k}: expected a color string"))?;
            let c = parse_color(s).ok_or_else(|| format!("{k}: unknown color '{s}'"))?;
            match k.as_str() {
                "base" => t.base = c,
                "text" => t.text = c,
                "subtle" => t.subtle = c,
                "accent" => t.accent = c,
                "ok" => t.ok = c,
                "warn" => t.warn = c,
                "err" => t.err = c,
                "highlight" => t.highlight = c,
                "surface" => t.surface = c,
                _ => return Err(format!("unknown theme slot '{k}'")),
            }
        }
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_themes_are_named_slots_only() {
        let t = Theme::from_toml("accent = \"#ff0000\"\nok = \"green\"").unwrap();
        assert_eq!(t.accent, Color::Rgb(255, 0, 0));
        assert_eq!(t.ok, Color::Green);
        assert!(Theme::from_toml("run = \"rm -rf /\"").is_err());
        assert!(Theme::from_toml("accent = \"#12\"").is_err());
        assert!(Theme::from_toml("accent = 5").is_err());
        assert_eq!(Theme::by_name("gentoo").base, Color::Rgb(0x2b, 0x25, 0x4a));
    }
}
