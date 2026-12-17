//! The colours both editions give methods, statuses and unsaved marks, as RGB.

pub type Rgb = [u8; 3];

pub const GREEN: Rgb = [40, 150, 70];
pub const ORANGE: Rgb = [200, 120, 0];
pub const RED: Rgb = [220, 80, 80];
const BLUE: Rgb = [70, 140, 230];

/// None: the toolkit's grey.
pub fn method_rgb(m: &str) -> Option<Rgb> {
    Some(match m {
        "GET" => GREEN,
        "POST" => ORANGE,
        "PUT" => BLUE,
        "PATCH" => [170, 110, 220],
        "DELETE" => RED,
        "QUERY" => [20, 145, 150],
        "GRAPHQL" => [229, 53, 171],
        _ => return None,
    })
}

pub fn status_rgb(status: u16) -> Rgb {
    match status {
        200..=299 => GREEN,
        300..=399 => BLUE,
        400..=499 => ORANGE,
        _ => RED,
    }
}
