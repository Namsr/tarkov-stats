use crate::axis_ocr_tensor::{Crop, Image};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Read;

pub(crate) const ROW_CENTERS: [usize; 5] = [243, 303, 363, 423, 483];
fn luma(image: &Image, x: usize, y: usize) -> f64 {
    let base = (y * image.width + x) * 4;
    let r = image.data[base];
    let g = image.data[base + 1];
    let b = image.data[base + 2];
    let a = image.data[base + 3];
    (0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)) * (f64::from(a) / 255.)
}
fn horizontal_rule(image: &Image, y: usize, low: f64) -> (usize, usize) {
    let (mut best_x, mut best, mut start, mut run) = (0, 0, 0, 0);
    for x in 0..image.width {
        let at = (y * image.width + x) * 4;
        let r = image.data[at];
        let g = image.data[at + 1];
        let b = image.data[at + 2];
        if r.max(g).max(b) - r.min(g).min(b) < 18 && (low..=180.).contains(&luma(image, x, y)) {
            if run == 0 {
                start = x;
            }
            run += 1;
            if run > best {
                best = run;
                best_x = start;
            }
        } else {
            run = 0;
        }
    }
    (best_x, best)
}
fn divider_coverage(image: &Image, x: isize, y: usize, scale: f64) -> f64 {
    let end = (image.height - 1).min((y as f64 + 353. * scale).floor() as usize);
    let stride = (scale.floor() as usize).max(1);
    let (mut lit, mut total) = (0_usize, 0_usize);
    for row in (y..=end).step_by(stride) {
        if (-1..=1).any(|dx| {
            luma(
                image,
                (x + dx).clamp(0, image.width as isize - 1) as usize,
                row,
            ) >= 42.
        }) {
            lit += 1;
        }
        total += 1;
    }
    if total == 0 {
        0.
    } else {
        lit as f64 / total as f64
    }
}
fn contrast(image: &Image, crop: Crop, stride: usize, bright_min: f64, dark_min: f64) -> bool {
    let (mut bright, mut dark, mut total) = (0_usize, 0_usize, 0_usize);
    let right = (crop.x + crop.width).min(image.width);
    let bottom = (crop.y + crop.height).min(image.height);
    for y in (crop.y..bottom).step_by(stride) {
        for x in (crop.x..right).step_by(stride) {
            let value = luma(image, x, y);
            bright += usize::from(value > 112.);
            dark += usize::from(value < 38.);
            total += 1;
        }
    }
    total > 0
        && bright as f64 / total as f64 >= bright_min
        && dark as f64 / total as f64 >= dark_min
}
fn has_rows(image: &Image, left: usize, rule_y: usize, scale: f64) -> bool {
    let stride = ((3. * scale).round() as usize).max(1);
    [104, 896].into_iter().all(|side| {
        let x = (left as f64 + f64::from(side) * scale).floor() as usize;
        let right = (left as f64 + f64::from(side + 660) * scale).ceil() as usize;
        ROW_CENTERS
            .into_iter()
            .filter(|&y| {
                let top = (rule_y as f64 + (y as f64 - 180.) * scale).floor() as usize;
                let bottom = (rule_y as f64 + (y as f64 - 140.) * scale).ceil() as usize;
                contrast(
                    image,
                    Crop {
                        x,
                        y: top,
                        width: right - x,
                        height: bottom - top,
                    },
                    stride,
                    0.005,
                    0.2,
                )
            })
            .count()
            >= 3
    })
}
pub(crate) fn detect(image: &Image, manual: bool) -> Option<Crop> {
    if !image.valid() {
        return None;
    }
    let minimum = if manual { 0.2 } else { 0.5 };
    let mut best: Option<(usize, usize, usize, f64)> = None;
    for y in 0..image.height {
        let (x, width) = horizontal_rule(image, y, 32.);
        if (width as f64) < image.width as f64 * 0.55 {
            continue;
        }
        let scale = width as f64 / 1584.;
        if y as f64 + 353. * scale > image.height as f64 + 2. {
            continue;
        }
        let cx = (x as f64 + width as f64 / 2.).round() as isize;
        let r = ((4. * scale).ceil() as isize).max(1);
        let divider = (-r..=r)
            .map(|p| divider_coverage(image, cx + p, y, scale))
            .fold(0., f64::max);
        if divider < minimum {
            continue;
        }
        let expected = y as f64 + 32. * scale;
        let tolerance = (scale.ceil() as isize).max(1);
        let paired = (-tolerance..=tolerance)
            .filter_map(|offset| {
                let next = (expected + offset as f64 + 0.5).floor() as isize;
                (next >= 0 && (next as usize) < image.height)
                    .then(|| horizontal_rule(image, next as usize, 20.).1)
            })
            .max()
            .unwrap_or(0);
        let score = divider
            + 0.16 * (paired as f64 / width as f64).min(1.)
            + 0.08 * width as f64 / image.width as f64;
        if best.is_some_and(|(_x, _y, _w, old)| score <= old + 0.0001)
            || manual && !has_rows(image, x, y, scale)
        {
            continue;
        }
        best = Some((x, y, width, score));
    }
    let (x, y, width, _) = best?;
    let scale = width as f64 / 1584.;
    let top = (y as f64 - 160. * scale).floor() as usize;
    let bottom = ((y as f64 + 353. * scale).ceil() as usize).min(image.height);
    let crop = Crop {
        x,
        y: top,
        width,
        height: bottom.checked_sub(top).filter(|&h| h > 0)?,
    };
    let stride = ((crop.width as f64 * crop.height as f64 / 80_000.)
        .sqrt()
        .floor() as usize)
        .max(1);
    contrast(image, crop, stride, 0.002, 0.12).then_some(crop)
}
#[derive(Serialize)]
pub(crate) struct Row {
    pub(crate) side: &'static str,
    pub(crate) index: usize,
    pub(crate) name: Crop,
    pub(crate) kills: Crop,
    pub(crate) deaths: Crop,
    pub(crate) assists: Crop,
}
#[derive(Serialize)]
pub(crate) struct Score {
    pub(crate) left: Crop,
    pub(crate) right: Crop,
}
#[derive(Serialize)]
pub(crate) struct Regions {
    pub(crate) score: Score,
    pub(crate) rows: Vec<Row>,
}
pub(crate) fn regions(crop: Crop) -> Option<Regions> {
    if crop.width == 0 || crop.height == 0 || crop.width > 24_000_000 || crop.height > 24_000_000 {
        return None;
    }
    let right = crop.x.checked_add(crop.width)?;
    let bottom = crop.y.checked_add(crop.height)?;
    let scale = (crop.width as f64 / 1584.).min(crop.height as f64 / 513.);
    let at = |x: usize, y: usize, w: usize, h: usize| {
        let left = (crop.x as f64 + x as f64 * scale).floor() as usize;
        let top = (crop.y as f64 + y as f64 * scale).floor() as usize;
        let end_x = ((crop.x as f64 + (x + w) as f64 * scale).ceil() as usize).min(right);
        let end_y = ((crop.y as f64 + (y + h) as f64 * scale).ceil() as usize).min(bottom);
        Crop {
            x: left,
            y: top,
            width: end_x.saturating_sub(left).max(1),
            height: end_y.saturating_sub(top).max(1),
        }
    };
    let mut rows = Vec::with_capacity(10);
    for (index, center) in ROW_CENTERS.into_iter().enumerate() {
        let y = center - 18;
        for (side, name_x, name_width, kda_start) in
            [("left", 104, 320, 626), ("right", 896, 310, 1426)]
        {
            rows.push(Row {
                side,
                index,
                name: at(name_x, center - 22, name_width, 44),
                kills: at(kda_start, y, 44, 36),
                deaths: at(kda_start + 50, y, 44, 36),
                assists: at(kda_start + 100, y, 44, 36),
            });
        }
    }
    Some(Regions {
        score: Score {
            left: at(730, 5, 54, 44),
            right: at(800, 5, 54, 44),
        },
        rows,
    })
}
pub(crate) fn run(args: &[String]) -> Result<Value, Box<dyn std::error::Error>> {
    if !args.is_empty() {
        return Err("usage: axis-ocr-layout < input.json".into());
    }
    const MAX: u64 = 24 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::io::stdin().take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err("Axis OCR fixture exceeds input limit".into());
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    let size = |name| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .ok_or("invalid dimension")
    };
    let rgba = STANDARD.decode(value["rgba"].as_str().ok_or("missing RGBA bytes")?)?;
    let image = Image {
        width: size("width")?,
        height: size("height")?,
        data: &rgba,
    };
    let crop = detect(&image, false);
    Ok(
        json!({"crop":crop,"candidate":detect(&image,true).is_some(),"regions":crop.and_then(regions)}),
    )
}
