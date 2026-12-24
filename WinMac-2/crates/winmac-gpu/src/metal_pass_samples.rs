//! Sample count for the Metal pass word, from the textures that will be attached.

/// A depth/stencil attachment contributes one count. With no attachments,
/// preserve the recorder's single-sample rasterization default.
pub(crate) fn render_pass_samples(
    colors: impl IntoIterator<Item = u32>,
    depth_stencil: Option<u32>,
) -> Result<u32, (u32, u32)> {
    let mut counts = colors.into_iter().chain(depth_stencil);
    let samples = counts.next().unwrap_or(1);
    for count in counts {
        if count != samples {
            return Err((samples, count));
        }
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::render_pass_samples;

    #[test]
    fn render_pass_samples_follow_color_and_depth_stencil_textures() {
        assert_eq!(render_pass_samples([4], None), Ok(4));
        assert_eq!(render_pass_samples([], Some(4)), Ok(4));
        assert_eq!(render_pass_samples([4, 4], Some(4)), Ok(4));
        assert_eq!(render_pass_samples([2, 2], Some(2)), Ok(2));
    }

    #[test]
    fn render_pass_samples_preserve_single_sample_and_attachmentless_passes() {
        assert_eq!(render_pass_samples([1, 1], Some(1)), Ok(1));
        assert_eq!(render_pass_samples([], None), Ok(1));
    }

    #[test]
    fn render_pass_samples_reject_mixed_attachments() {
        assert_eq!(render_pass_samples([1, 4], None), Err((1, 4)));
        assert_eq!(render_pass_samples([4, 1], None), Err((4, 1)));
        assert_eq!(render_pass_samples([4], Some(1)), Err((4, 1)));
        assert_eq!(render_pass_samples([1], Some(4)), Err((1, 4)));
    }
}
