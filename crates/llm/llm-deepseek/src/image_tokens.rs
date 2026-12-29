//! DeepSeek published vision-token accounting, ported from official
//! `@deepseek-ai/dsh-llm-deepseek/image-tokens` (dsh 0.4.0-alpha.2).
//!
//! The provider uses a 14-pixel patch grid with 3:1 downsampling per axis and
//! caps one request image at 1024 tokens. Images below the 544x544 total-pixel
//! floor are scaled up before projection; request dimensions never exceed the
//! source and never enlarge small images.

/// Vision patch edge in pixels.
const PATCH_SIZE: u64 = 14;
/// Per-axis patch-to-token downsampling ratio.
const DOWNSAMPLE_RATIO: u64 = 3;
/// Provider cap on tokens for one request image.
const MAX_IMAGE_TOKENS: u64 = 1024;
/// Total-pixel floor; smaller images are scaled up before grid projection.
pub(crate) const MIN_IMAGE_PIXELS: u64 = 544 * 544;
/// Pixels covered by one token cell along either axis.
const CELL_SIZE: u64 = PATCH_SIZE * DOWNSAMPLE_RATIO;

const fn int_div(value: u64, divisor: u64) -> u64 {
    value / divisor
}

const fn ceil_div(value: u64, divisor: u64) -> u64 {
    (value + divisor - 1) / divisor
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GridResize {
    grid_height: u64,
    grid_width: u64,
    best_height: u64,
    best_width: u64,
    num_tokens: u64,
}

/// Token count of one grid: every row carries a separator, plus two framing tokens.
fn grid_tokens(grid_height: u64, grid_width: u64) -> u64 {
    grid_height
        .saturating_mul(grid_width.saturating_add(1))
        .saturating_add(2)
}

/// Token-cell count along one padded pixel axis.
fn grid_cells(padded_length: u64) -> u64 {
    ceil_div(int_div(padded_length, PATCH_SIZE), DOWNSAMPLE_RATIO)
}

/// Solve the largest grid within `budget` tokens preserving the aspect ratio.
fn solve_resize_ratio(height: u64, width: u64, budget: u64) -> GridResize {
    let aspect = height as f64 / width as f64;
    let ideal_grid_width = ((budget - 2) as f64 / aspect + 0.25).sqrt() - 0.5;
    let ideal_grid_height = ideal_grid_width * aspect;
    let (best_height, best_width) = if ideal_grid_width < 1.0 {
        let solved_grid_width = 1_u64;
        let solved_grid_height = int_div(budget - 2, solved_grid_width + 1);
        (
            solved_grid_height * CELL_SIZE,
            solved_grid_width * CELL_SIZE,
        )
    } else if ideal_grid_height < 1.0 {
        let solved_grid_height = 1_u64;
        let solved_grid_width = int_div(budget - 2, solved_grid_height).saturating_sub(1);
        (
            solved_grid_height * CELL_SIZE,
            solved_grid_width * CELL_SIZE,
        )
    } else {
        let solved_grid_width = ideal_grid_width.trunc() as u64;
        let solved_grid_height = ideal_grid_height.trunc() as u64;
        let scale = ((solved_grid_width * CELL_SIZE) as f64 / width as f64)
            .min((solved_grid_height * CELL_SIZE) as f64 / height as f64);
        (
            ((height as f64 * scale / PATCH_SIZE as f64).trunc() as u64) * PATCH_SIZE,
            ((width as f64 * scale / PATCH_SIZE as f64).trunc() as u64) * PATCH_SIZE,
        )
    };
    let grid_height = grid_cells(best_height);
    let grid_width = grid_cells(best_width);
    GridResize {
        grid_height,
        grid_width,
        best_height,
        best_width,
        num_tokens: grid_tokens(grid_height, grid_width),
    }
}

/// Project padded pixel dimensions onto the largest in-budget token grid.
fn safe_resize(height: u64, width: u64, padded_height: u64, padded_width: u64) -> GridResize {
    let grid_height = grid_cells(padded_height);
    let grid_width = grid_cells(padded_width);
    let direct = GridResize {
        grid_height,
        grid_width,
        best_height: padded_height,
        best_width: padded_width,
        num_tokens: grid_tokens(grid_height, grid_width),
    };
    if direct.num_tokens <= MAX_IMAGE_TOKENS {
        return direct;
    }
    let solved = solve_resize_ratio(height, width, MAX_IMAGE_TOKENS);
    debug_assert!(
        solved.num_tokens <= MAX_IMAGE_TOKENS,
        "deepseek image tokens: no grid fits the token budget for {width}x{height}"
    );
    solved
}

/// One scale-pad-project pass; the caller iterates it to a fixpoint.
fn resize_once(width: u64, height: u64) -> GridResize {
    let mut scaled_width = width;
    let mut scaled_height = height;
    let pixels = scaled_width.saturating_mul(scaled_height);
    if pixels < MIN_IMAGE_PIXELS && pixels > 0 {
        let scale = (MIN_IMAGE_PIXELS as f64 / pixels as f64).sqrt();
        scaled_width = (scaled_width as f64 * scale).trunc() as u64;
        scaled_height = (scaled_height as f64 * scale).trunc() as u64;
    }
    let padded_width = ceil_div(scaled_width, PATCH_SIZE) * PATCH_SIZE;
    let padded_height = ceil_div(scaled_height, PATCH_SIZE) * PATCH_SIZE;
    safe_resize(scaled_height, scaled_width, padded_height, padded_width)
}

/// Vision tokens DeepSeek charges for one request image of the given dimensions.
pub(crate) fn deepseek_image_tokens(width: u64, height: u64) -> u64 {
    let mut result = resize_once(width.max(1), height.max(1));
    for _ in 1..10 {
        let next = resize_once(result.best_width, result.best_height);
        if next == result {
            return result.num_tokens;
        }
        result = next;
    }
    panic!("deepseek image tokens: resize did not converge for {width}x{height}")
}

/// Compute aspect-preserving integer dimensions with an exact long edge; a
/// long edge at or above the source returns the source unchanged.
pub(crate) fn long_edge_dimensions(width: u64, height: u64, long_edge: u64) -> (u64, u64) {
    if long_edge >= width.max(height) {
        return (width, height);
    }
    if width >= height {
        (
            long_edge,
            (long_edge as f64 * height as f64 / width as f64)
                .round()
                .max(1.0) as u64,
        )
    } else {
        (
            (long_edge as f64 * width as f64 / height as f64)
                .round()
                .max(1.0) as u64,
            long_edge,
        )
    }
}

/// Dimensions the harness sends so the provider keeps the whole image: the
/// source itself when its patch-padded grid fits the token cap, otherwise the
/// source aspect ratio at the solved grid's long edge. Small images are never enlarged.
pub(crate) fn deepseek_request_image_dimensions(width: u64, height: u64) -> (u64, u64) {
    let width = width.max(1);
    let height = height.max(1);
    let padded_width = ceil_div(width, PATCH_SIZE) * PATCH_SIZE;
    let padded_height = ceil_div(height, PATCH_SIZE) * PATCH_SIZE;
    if grid_tokens(grid_cells(padded_height), grid_cells(padded_width)) <= MAX_IMAGE_TOKENS {
        return (width, height);
    }
    let solved = solve_resize_ratio(height, width, MAX_IMAGE_TOKENS);
    let long_edge = if width >= height {
        solved.best_width
    } else {
        solved.best_height
    };
    long_edge_dimensions(width, height, long_edge)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_reference_images_like_the_provider_calculator() {
        for (width, height, expected) in [
            (100, 100, 184),
            (544, 544, 184),
            (640, 480, 206),
            (800, 800, 422),
            (1024, 768, 496),
            (1066, 600, 407),
            (1300, 1300, 994),
            (1920, 1080, 968),
            (2000, 2000, 994),
            (5000, 5000, 994),
            (300, 50, 200),
            (8192, 100, 593),
            (16, 8192, 590),
        ] {
            assert_eq!(
                deepseek_image_tokens(width, height),
                expected,
                "unexpected image token price for {width}x{height}"
            );
        }
    }

    #[test]
    fn caps_every_image_at_1024_tokens_regardless_of_source_size() {
        for (width, height) in [
            (2000, 2000),
            (5000, 5000),
            (8192, 8192),
            (16, 8192),
            (9000, 1),
            (1, 9000),
        ] {
            assert!(deepseek_image_tokens(width, height) <= 1024);
        }
    }

    #[test]
    fn prices_small_images_at_the_documented_scale_up_floor() {
        assert_eq!(
            deepseek_image_tokens(100, 100),
            deepseek_image_tokens(544, 544)
        );
    }

    #[test]
    fn solves_single_row_and_single_column_grids_for_extreme_aspects() {
        assert_eq!(deepseek_image_tokens(9000, 1), 1024);
        assert_eq!(deepseek_image_tokens(1, 9000), 1024);
    }

    #[test]
    fn converges_through_repeated_projection_passes() {
        assert_eq!(deepseek_image_tokens(12, 1123), 380);
        assert_eq!(deepseek_image_tokens(89, 2076), 254);
    }

    #[test]
    fn request_dimensions_can_cross_a_token_cell_boundary() {
        let (width, height) = deepseek_request_image_dimensions(1224, 1429);
        assert_eq!((width, height), (1187, 1386));
        assert_eq!(deepseek_image_tokens(1224, 1429), 959);
        assert_eq!(deepseek_image_tokens(width, height), 992);
    }

    #[test]
    fn request_dimensions_stay_unchanged_when_the_padded_grid_fits() {
        for (width, height) in [(800, 800), (1302, 1302), (8192, 78), (1, 9000)] {
            assert_eq!(
                deepseek_request_image_dimensions(width, height),
                (width, height)
            );
        }
    }

    #[test]
    fn request_dimensions_downscale_to_the_solved_long_edge() {
        for (width, height, expected_width, expected_height) in [
            (1303, 1303, 1302, 1302),
            (2048, 2048, 1302, 1302),
            (2048, 1024, 1848, 924),
            (3840, 2160, 1708, 961),
            (1080, 2400, 838, 1862),
        ] {
            let sent = deepseek_request_image_dimensions(width, height);
            assert_eq!(sent, (expected_width, expected_height));
            assert_eq!(
                deepseek_image_tokens(sent.0, sent.1),
                deepseek_image_tokens(width, height)
            );
        }
    }
}
