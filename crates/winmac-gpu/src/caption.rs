//! The visible window caption: the window name followed by our statistics.

const SEPARATOR: &str = " | WinMac ";

/// Replaces the suffix left by an earlier presenter. A replacement swap
/// chain reads the visible caption, which already contains that suffix.
pub(crate) fn with_stats(caption: &[u16], stats: &str) -> Vec<u16> {
    let title: Vec<_> = crate::window_title().encode_utf16().collect();
    if let Some(rest) = caption.strip_prefix(title.as_slice()) {
        let divider: Vec<_> = " | ".encode_utf16().collect();
        if rest.is_empty()
            || rest
                .strip_prefix(divider.as_slice())
                .is_some_and(looks_like_stats)
        {
            return format!("{} | {stats}", crate::window_title())
                .encode_utf16()
                .collect();
        }
    }
    let separator: Vec<u16> = SEPARATOR.encode_utf16().collect();
    let base_len = caption
        .windows(separator.len())
        .enumerate()
        .rev()
        .find(|(at, part)| {
            **part == separator[..] && looks_like_stats(&caption[*at + separator.len()..])
        })
        .map_or(caption.len(), |(at, _)| at);
    caption[..base_len]
        .iter()
        .copied()
        .chain(separator)
        .chain(stats.encode_utf16())
        .collect()
}

/// Whether `text` has the exact shape Meter appends. The separator alone is
/// not enough: a title's own caption may contain ` | WinMac `.
fn looks_like_stats(text: &[u16]) -> bool {
    let Ok(text) = String::from_utf16(text) else {
        return false;
    };
    let mut words = text.split_whitespace();
    words.next().is_some_and(|v| v.parse::<u64>().is_ok())
        && words.next() == Some("fps")
        && words.next().is_some_and(|v| v.parse::<f64>().is_ok())
        && words.next() == Some("ms/frame")
        && words.next().is_some_and(|v| v.parse::<u64>().is_ok())
        && words.next() == Some("draws/frame")
        && words.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::with_stats;

    fn text(wide: &[u16]) -> String {
        String::from_utf16_lossy(wide)
    }

    #[test]
    fn winmac_appears_once_across_presenter_changes() {
        let title = crate::window_title();
        let base: Vec<_> = title.encode_utf16().collect();
        let first = with_stats(&base, "30 fps 33.3 ms/frame 100 draws/frame");
        assert_eq!(
            text(&first),
            format!("{title} | 30 fps 33.3 ms/frame 100 draws/frame")
        );
        let next = with_stats(&first, "60 fps 16.7 ms/frame 200 draws/frame");
        assert_eq!(
            text(&next),
            format!("{title} | 60 fps 16.7 ms/frame 200 draws/frame")
        );
    }

    #[test]
    fn statistics_replace_the_previous_suffix_and_preserve_the_base_title() {
        let base = "Synthetic base | WinMac base | window";
        let mut caption: Vec<u16> = base.encode_utf16().collect();

        caption = with_stats(&caption, "0 fps 2973.1 ms/frame 4456 draws/frame");
        assert_eq!(
            text(&caption),
            "Synthetic base | WinMac base | window | WinMac 0 fps 2973.1 ms/frame 4456 draws/frame"
        );

        // A replacement presenter reads the caption left by the previous one.
        caption = with_stats(&caption, "1 fps 1425.4 ms/frame 4715 draws/frame");
        assert_eq!(
            text(&caption),
            "Synthetic base | WinMac base | window | WinMac 1 fps 1425.4 ms/frame 4715 draws/frame"
        );
    }
}
