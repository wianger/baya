//! The driver's settings file, `vdd_settings.xml`: the modes it offers are
//! every `<resolution>` at its own `<refresh_rate>` and at each global
//! `<g_refresh_rate>`. The driver reads the file only when it starts, so a
//! mode added here needs a reload.
//!
//! Edits are insertions into the file as it is: its comments, order and
//! every other setting stay as the user or the driver's own tool left
//! them.

use std::fmt::Write as _;

/// A mode the virtual screen is to offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
}

/// `xml` offering `mode` too, or `None` when it already does.
///
/// # Errors
/// The file has no `<resolutions>` or `<global>` section to add to.
pub fn offering(xml: &str, mode: Mode) -> Result<Option<String>, String> {
    let plain = without_comments(xml);
    let globals = values(&plain, "g_refresh_rate");
    let resolution = blocks(&plain, "resolution").into_iter().find(|block| {
        values(block, "width").first() == Some(&u32::from(mode.width))
            && values(block, "height").first() == Some(&u32::from(mode.height))
    });
    let fps = u32::from(mode.fps);
    match resolution {
        Some(block) if globals.contains(&fps) || values(block, "refresh_rate").contains(&fps) => {
            Ok(None)
        }
        Some(_) => {
            let at = closing(&plain, "global")?;
            let mut out = xml[..at].to_owned();
            let _ = write!(out, "    <g_refresh_rate>{fps}</g_refresh_rate>\n    ");
            out.push_str(&xml[at..]);
            Ok(Some(out))
        }
        None => {
            let at = closing(&plain, "resolutions")?;
            let mut out = xml[..at].to_owned();
            let _ = write!(
                out,
                "    <resolution>\n            <width>{}</width>\n            <height>{}</height>\n            <refresh_rate>{fps}</refresh_rate>\n        </resolution>\n    ",
                mode.width, mode.height
            );
            out.push_str(&xml[at..]);
            Ok(Some(out))
        }
    }
}

/// `xml` with every comment blanked, byte for byte, so that positions in
/// it are positions in `xml`.
fn without_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find("-->")
            .map_or(rest.len(), |e| start + e + 3);
        out.extend(std::iter::repeat_n(' ', end - start));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The position of `</tag>` in `plain`.
fn closing(plain: &str, tag: &str) -> Result<usize, String> {
    plain
        .find(&format!("</{tag}>"))
        .ok_or_else(|| format!("the settings have no <{tag}> section"))
}

/// The text inside each `<tag>…</tag>`.
fn blocks<'a>(plain: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = plain;
    while let Some(start) = rest.find(&open) {
        let inner = &rest[start + open.len()..];
        let Some(end) = inner.find(&close) else { break };
        out.push(&inner[..end]);
        rest = &inner[end + close.len()..];
    }
    out
}

/// The numbers inside each `<tag>…</tag>`; others are skipped.
fn values(plain: &str, tag: &str) -> Vec<u32> {
    blocks(plain, tag)
        .into_iter()
        .filter_map(|v| v.trim().parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Mode, offering};

    const SHIPPED: &str = "<?xml version='1.0' encoding='utf-8'?>
<vdd_settings>
    <monitors>
        <count>1</count>
    </monitors>
    <global>
        <!-- Global refresh rates - applied to all resolutions -->
        <g_refresh_rate>60</g_refresh_rate>
        <g_refresh_rate>120</g_refresh_rate>
    </global>
    <resolutions>
        <resolution>
            <width>1920</width>
            <height>1080</height>
            <refresh_rate>30</refresh_rate>
        </resolution>
        <!-- <resolution><width>2424</width><height>1080</height><refresh_rate>90</refresh_rate></resolution> -->
    </resolutions>
</vdd_settings>
";

    fn mode(width: u16, height: u16, fps: u8) -> Mode {
        Mode { width, height, fps }
    }

    #[test]
    fn a_mode_on_offer_changes_nothing() {
        assert_eq!(offering(SHIPPED, mode(1920, 1080, 60)), Ok(None));
        assert_eq!(offering(SHIPPED, mode(1920, 1080, 30)), Ok(None));
    }

    #[test]
    fn a_new_size_is_added_and_then_on_offer() {
        let out = offering(SHIPPED, mode(2424, 1080, 60)).unwrap().unwrap();
        assert!(out.contains(
            "        <resolution>\n            <width>2424</width>\n            <height>1080</height>\n            <refresh_rate>60</refresh_rate>\n        </resolution>\n    </resolutions>"
        ), "{out}");
        assert_eq!(offering(&out, mode(2424, 1080, 60)), Ok(None));
        assert_eq!(
            offering(&out, mode(2424, 1080, 120)),
            Ok(None),
            "the global rates apply to it"
        );
        // Everything else is as it was.
        assert_eq!(out.replace(
            "    <resolution>\n            <width>2424</width>\n            <height>1080</height>\n            <refresh_rate>60</refresh_rate>\n        </resolution>\n    ",
            ""
        ), SHIPPED);
    }

    #[test]
    fn a_commented_out_mode_is_not_on_offer() {
        assert!(offering(SHIPPED, mode(2424, 1080, 90)).unwrap().is_some());
    }

    #[test]
    fn a_new_rate_for_a_known_size_becomes_global() {
        let out = offering(SHIPPED, mode(1920, 1080, 90)).unwrap().unwrap();
        assert!(out.contains("<g_refresh_rate>120</g_refresh_rate>\n        <g_refresh_rate>90</g_refresh_rate>\n    </global>"), "{out}");
        assert_eq!(offering(&out, mode(1920, 1080, 90)), Ok(None));
    }

    #[test]
    fn comments_with_other_scripts_keep_positions() {
        let xml = SHIPPED.replace("Global refresh rates", "全局刷新率");
        let out = offering(&xml, mode(2424, 1080, 60)).unwrap().unwrap();
        assert!(out.contains("全局刷新率"));
        assert!(
            out.ends_with("</resolution>\n    </resolutions>\n</vdd_settings>\n"),
            "{out}"
        );
    }

    #[test]
    fn settings_without_the_sections_are_refused() {
        assert!(offering("<vdd_settings/>", mode(2424, 1080, 60)).is_err());
    }
}
