//! Catalog artwork served by the bridge. HTTP requests never touch the filesystem.

struct Icon {
    id: &'static str,
    stem: &'static str,
    light: &'static [u8],
    dark: &'static [u8],
}

macro_rules! icon {
    ($id:literal, $stem:literal) => {
        Icon {
            id: $id,
            stem: $stem,
            light: include_bytes!(concat!("../../assets/icons/light/", $stem, ".png")),
            dark: include_bytes!(concat!("../../assets/icons/dark/", $stem, ".png")),
        }
    };
}

static ICONS: &[Icon] = &[
    icon!("auto-edit", "auto-edit"),
    icon!("auto-explorer", "file-manager"),
    icon!("auto-scape", "browser"),
    icon!("auto-jade", "jade-garden"),
    icon!("auto-store", "widgets-gallery"),
    icon!("auto-input", "config"),
    icon!("auto-term", "terminal"),
    icon!("auto-calc", "calculator"),
    icon!("auto-notes", "notes"),
    icon!("auto-todo", "todo"),
    icon!("auto-calendar", "calendar"),
    icon!("auto-charts", "charts"),
    icon!("auto-launcher", "launcher"),
];

pub(crate) fn icon_stem_for_app(id: &str) -> &'static str {
    ICONS
        .iter()
        .find(|icon| icon.id == id)
        .map_or("", |icon| icon.stem)
}

pub(crate) fn icon_src_for_app(id: &str) -> String {
    match icon_stem_for_app(id) {
        "" => String::new(),
        stem => format!("iconfile:{stem}"),
    }
}

pub(crate) fn png(path: &str) -> Option<&'static [u8]> {
    let (theme, file) = path.strip_prefix("/api/store/icon/")?.split_once('/')?;
    let stem = file.strip_suffix(".png")?;
    let icon = ICONS.iter().find(|icon| icon.stem == stem)?;
    match theme {
        "light" => Some(icon.light),
        "dark" => Some(icon.dark),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::icon_http_url;

    #[test]
    fn every_catalog_icon_has_two_embedded_pngs() {
        assert_eq!(ICONS.len(), 13);
        for icon in ICONS {
            let stem = icon_stem_for_app(icon.id);
            assert_eq!(stem, icon.stem);
            assert_eq!(icon_src_for_app(icon.id), format!("iconfile:{stem}"));
            assert!(
                icon.light != icon.dark,
                "same image for both themes: {stem}"
            );
            let base = "http://127.0.0.1:24680";
            for (theme, bytes) in [("light", icon.light), ("dark", icon.dark)] {
                assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{theme}/{stem}");
                let url = icon_http_url(base, theme, stem);
                assert!(png(url.strip_prefix(base).unwrap()) == Some(bytes), "{url}");
            }
        }
        assert_eq!(icon_src_for_app("third-party"), "");
    }

    #[test]
    fn only_exact_catalog_icon_paths_are_served() {
        for suffix in [
            "other/auto-edit.png",
            "dark/../light/auto-edit.png",
            "dark/auto-edit.svg",
            "dark/Auto-edit.png",
            "dark/sub/auto-edit.png",
            "light/sub\\auto-edit.png",
            "dark/third-party.png",
            "dark/",
        ] {
            assert!(
                png(&format!("/api/store/icon/{suffix}")).is_none(),
                "{suffix}"
            );
        }
    }
}
