//! Screenshots in a size that the model sees unchanged.
//!
//! A larger picture is scaled down on the way to the model, which then answers with positions in
//! the smaller picture. Scaling it here instead keeps both sizes known, so that a position can be
//! taken back to the window.

/// Use a budget of 1568 visual patches of 28 x 28 pixels, with a 1568-pixel long edge.
const MAX_SIDE: u32 = 1568;
const MAX_SQUARES: u32 = 1568;
const SQUARE: u32 = 28;

/// The size at which the model gets a picture of `width` x `height` pixels.
pub fn picture_size([width, height]: [u32; 2]) -> [u32; 2] {
    if width == 0 || height == 0 {
        return [width, height];
    }
    let longer = width.max(height);
    let scaled = |length: u32, side: u32| ((f64::from(length) * f64::from(side) / f64::from(longer)).round() as u32).max(1);
    (1..=longer.min(MAX_SIDE))
        .rev()
        .map(|side| [scaled(width, side), scaled(height, side)])
        .find(|[width, height]| width.div_ceil(SQUARE) * height.div_ceil(SQUARE) <= MAX_SQUARES)
        .unwrap_or([width, height])
}

/// The pixel of a client area of `client` pixels that is at `position` in the model's picture of it.
pub fn client_position(client: [u32; 2], position: [i32; 2]) -> [i32; 2] {
    let picture = picture_size(client);
    std::array::from_fn(|axis| {
        if picture[axis] == client[axis] {
            return position[axis];
        }
        let middle = f64::from(position[axis]) + 0.5;
        (middle * f64::from(client[axis]) / f64::from(picture[axis])).floor() as i32
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn large_pictures_get_the_size_that_the_model_would_give_them() {
        // Sizes from the vision guide of the Claude API.
        assert_eq!(picture_size([1920, 1080]), [1456, 819]);
        assert_eq!(picture_size([1075, 1520]), [924, 1307]);
        for unchanged in [[0, 0], [1, 1], [800, 600], [1092, 1092], [1568, 784]] {
            assert_eq!(picture_size(unchanged), unchanged);
        }
        assert_eq!(picture_size([20_000, 1]), [1568, 1]);
    }

    proptest! {
        #[test]
        fn every_position_in_the_picture_is_taken_back_to_the_same_place_in_the_window(
            client in [1u32..8_000, 1u32..8_000],
            share in [0.0f64..1.0, 0.0f64..1.0],
        ) {
            let picture = picture_size(client);
            prop_assert!(picture[0].max(picture[1]) <= MAX_SIDE);
            prop_assert!(picture[0].div_ceil(SQUARE) * picture[1].div_ceil(SQUARE) <= MAX_SQUARES);
            let position: [i32; 2] = std::array::from_fn(|axis| (share[axis] * f64::from(picture[axis])) as i32);
            let target = client_position(client, position);
            for axis in 0..2 {
                prop_assert!((0..client[axis] as i32).contains(&target[axis]));
                let pixel = f64::from(client[axis]) / f64::from(picture[axis]);
                let wanted = f64::from(position[axis]) * pixel;
                prop_assert!((f64::from(target[axis]) - wanted).abs() <= pixel, "{position:?} of {picture:?} became {target:?} of {client:?}");
            }
        }
    }
}
