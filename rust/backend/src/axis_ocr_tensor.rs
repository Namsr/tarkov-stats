use crate::config::trim;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Read;

const MAX_PIXELS: usize = 24_000_000;
const MAX_NAME_REGION: usize = 1_000_000;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Crop {
    pub(crate) x: usize,
    pub(crate) y: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
}
pub(crate) struct Image<'a> {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) data: &'a [u8],
}
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Name,
    Number,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Prepared {
    pub(crate) data: Vec<f32>,
    pub(crate) dims: [usize; 4],
    pub(crate) resized_width: usize,
    pub(crate) source_crop: Crop,
}
impl Image<'_> {
    pub(crate) fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self
                .width
                .checked_mul(self.height)
                .is_some_and(|p| p <= MAX_PIXELS && p * 4 == self.data.len())
    }
    fn channel(&self, crop: Crop, x: usize, y: usize, c: usize) -> f64 {
        f64::from(self.data[((crop.y + y) * self.width + crop.x + x) * 4 + c])
    }
}
fn integer_crop(raw: &Value, image: &Image) -> Result<Crop> {
    let get = |key| {
        raw.get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .ok_or("invalid Axis OCR crop")
    };
    let (x, y, w, h) = (get("x")?, get("y")?, get("width")?, get("height")?);
    if x < 0. || y < 0. || w <= 0. || h <= 0. {
        return Err("invalid Axis OCR crop");
    }
    let right = (x + w).ceil();
    let bottom = (y + h).ceil();
    if right > image.width as f64 || bottom > image.height as f64 {
        return Err("Axis OCR crop outside image");
    }
    let x = x.floor() as usize;
    let y = y.floor() as usize;
    Ok(Crop {
        x,
        y,
        width: (right as usize)
            .checked_sub(x)
            .filter(|&v| v > 0)
            .ok_or("invalid Axis OCR crop")?,
        height: (bottom as usize)
            .checked_sub(y)
            .filter(|&v| v > 0)
            .ok_or("invalid Axis OCR crop")?,
    })
}
fn tight(image: &Image, crop: Crop) -> Result<Crop> {
    let (width, height) = (crop.width, crop.height);
    let area = width * height;
    if area > MAX_NAME_REGION {
        return Err("Axis OCR name region exceeds pixel limit");
    }
    if width < 3 || height < 3 {
        return Ok(crop);
    }
    let mut mask = vec![false; area];
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let luma = 0.299 * image.channel(crop, x, y, 0)
                + 0.587 * image.channel(crop, x, y, 1)
                + 0.114 * image.channel(crop, x, y, 2);
            if luma.round() >= 105. {
                mask[y * width + x] = true;
            }
        }
    }
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    let mut queue = Vec::new();
    for start in 0..area {
        if !mask[start] {
            continue;
        }
        mask[start] = false;
        queue.clear();
        queue.push(start);
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0, 0);
        let mut i = 0;
        while i < queue.len() {
            let index = queue[i];
            i += 1;
            let x = index % width;
            let y = index / width;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            for ny in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let next = ny * width + nx;
                    if mask[next] {
                        mask[next] = false;
                        queue.push(next);
                    }
                }
            }
        }
        if queue.len() < 2 || max_x >= width - 3 {
            continue;
        }
        left = left.min(min_x);
        top = top.min(min_y);
        right = right.max(max_x);
        bottom = bottom.max(max_y);
    }
    if right < left || bottom < top {
        return Ok(crop);
    }
    let left = left.saturating_sub(3);
    let top = top.saturating_sub(2);
    let right = (right + 4).min(width);
    let bottom = (bottom + 3).min(height);
    Ok(Crop {
        x: crop.x + left,
        y: crop.y + top,
        width: right - left,
        height: bottom - top,
    })
}
fn bilinear(image: &Image, crop: Crop, resized: usize, x: usize, y: usize, channel: usize) -> f64 {
    let sx = (x as f64 + 0.5) * crop.width as f64 / resized as f64 - 0.5;
    let sy = (y as f64 + 0.5) * crop.height as f64 / 48. - 0.5;
    let x0 = sx.floor() as isize;
    let y0 = sy.floor() as isize;
    let dx = sx - x0 as f64;
    let dy = sy - y0 as f64;
    let sample = |x: isize, y: isize| {
        image.channel(
            crop,
            x.clamp(0, crop.width as isize - 1) as usize,
            y.clamp(0, crop.height as isize - 1) as usize,
            channel,
        )
    };
    let top = sample(x0, y0) * (1. - dx) + sample(x0 + 1, y0) * dx;
    let bottom = sample(x0, y0 + 1) * (1. - dx) + sample(x0 + 1, y0 + 1) * dx;
    (top * (1. - dy) + bottom * dy).round().clamp(0., 255.)
}
pub(crate) fn prepare(image: &Image, region: Crop, kind: Kind) -> Result<Prepared> {
    if !image.valid() {
        return Err("invalid Axis OCR image pixels");
    }
    if region.width == 0
        || region.height == 0
        || region.x >= image.width
        || region.y >= image.height
        || region.width > image.width - region.x
        || region.height > image.height - region.y
    {
        return Err("Axis OCR crop outside image");
    }
    let crop = match kind {
        Kind::Number => region,
        Kind::Name => tight(image, region)?,
    };
    let ratio = crop.width as f64 / crop.height as f64;
    let width = (48. * (320_f64 / 48.).max(ratio)).trunc().clamp(1., 3200.) as usize;
    let resized = width.min((48. * ratio).ceil() as usize);
    let plane = 48 * width;
    let mut data = vec![0_f32; 3 * plane];
    for y in 0..48 {
        for x in 0..resized {
            for c in 0..3 {
                let sample = bilinear(image, crop, resized, x, y, 2 - c);
                data[c * plane + y * width + x] = ((sample / 255. - 0.5) / 0.5) as f32;
            }
        }
    }
    Ok(Prepared {
        data,
        dims: [1, 3, 48, width],
        resized_width: resized,
        source_crop: crop,
    })
}
#[derive(Serialize)]
pub(crate) struct Text {
    pub(crate) text: String,
    pub(crate) confidence: f64,
}
pub(crate) fn decode(
    probabilities: &[f32],
    timesteps: usize,
    classes: usize,
    dictionary: &[String],
) -> Result<Text> {
    if timesteps < 1
        || classes != dictionary.len().saturating_add(1)
        || timesteps.checked_mul(classes) != Some(probabilities.len())
    {
        return Err("invalid Axis OCR CTC shape");
    }
    let mut text = String::new();
    let mut prev = None;
    let (mut total, mut count) = (0_f64, 0_u64);
    for row in probabilities.chunks_exact(classes) {
        let (mut best, mut confidence) = (0_usize, f32::NEG_INFINITY);
        for (i, &probability) in row.iter().enumerate() {
            if !probability.is_finite() {
                return Err("invalid Axis OCR CTC probability");
            }
            if probability > confidence {
                best = i;
                confidence = probability;
            }
        }
        if best != 0 && prev != Some(best) {
            text.push_str(&dictionary[best - 1]);
            total += f64::from(confidence.clamp(0., 1.));
            count += 1;
        }
        prev = Some(best);
    }
    Ok(Text {
        text,
        confidence: if count == 0 { 0. } else { total / count as f64 },
    })
}
fn delimiter(c: char) -> bool {
    matches!(c, '|' | ',' | ';' | ':') || trim(c.encode_utf8(&mut [0_u8; 4])).is_empty()
}
pub(crate) fn counters(input: &str, count: usize) -> Option<Vec<i64>> {
    if input.encode_utf16().count() > 256 || !(1..=10).contains(&count) {
        return None;
    }
    let parts = input
        .split(delimiter)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>();
    if parts.len() != count {
        return None;
    }
    parts
        .into_iter()
        .map(|t| {
            (t.len() <= 4 && t.bytes().all(|b| b.is_ascii_digit()))
                .then_some(t)?
                .parse()
                .ok()
        })
        .collect()
}
pub(crate) fn run(args: &[String]) -> std::result::Result<Value, Box<dyn std::error::Error>> {
    if !args.is_empty() {
        return Err("usage: axis-ocr-tensor < input.json".into());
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
    match value["operation"].as_str() {
        Some("prepare") => {
            let encoded = value["rgba"].as_str().ok_or("missing RGBA bytes")?;
            let data = STANDARD.decode(encoded)?;
            let image = Image {
                width: size("width")?,
                height: size("height")?,
                data: &data,
            };
            let crop = integer_crop(&value["region"], &image)?;
            let kind = match value["kind"].as_str() {
                Some("name") => Kind::Name,
                Some("number") => Kind::Number,
                _ => return Err("invalid Axis OCR input kind".into()),
            };
            let prepared = prepare(&image, crop, kind)?;
            let result = prepared
                .data
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>();
            Ok(
                json!({"dims":prepared.dims,"resizedWidth":prepared.resized_width,"sourceCrop":prepared.source_crop,
                "tensor":STANDARD.encode(result)}),
            )
        }
        Some("decode") => {
            let dictionary = serde_json::from_value::<Vec<String>>(value["dictionary"].clone())?;
            let data = STANDARD.decode(
                value["probabilities"]
                    .as_str()
                    .ok_or("missing CTC probabilities")?,
            )?;
            let (chunks, remainder) = data.as_chunks::<4>();
            if !remainder.is_empty() {
                return Err("invalid CTC probability bytes".into());
            }
            let values = chunks
                .iter()
                .map(|v| f32::from_le_bytes(*v))
                .collect::<Vec<_>>();
            let outcome = decode(&values, size("timesteps")?, size("classes")?, &dictionary)?;
            Ok(
                json!({"text":outcome.text,"confidence":outcome.confidence,"counters":counters(&outcome.text,1)}),
            )
        }
        Some("counters") => Ok(json!(counters(
            value["text"].as_str().ok_or("invalid OCR counter text")?,
            size("count")?
        ))),
        _ => Err("invalid Axis OCR fixture operation".into()),
    }
}
