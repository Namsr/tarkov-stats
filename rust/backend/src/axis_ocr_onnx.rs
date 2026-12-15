use crate::{
    axis_ocr_layout::{self, Row},
    axis_ocr_tensor::{self, Crop, Image, Kind, Text},
    config::trim,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ort::{
    session::{Session, builder::GraphOptimizationLevel},
    value::Tensor,
};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MODEL_SHA: &str = "b5f833dfc5d0eb71da397b4efa06ebeee9b431b690a47d6af40d77d8eabc557f";
const DICT_SHA: &str = "aacaf96815efa84ee4ad0562a94114cb3ade0a0039814afe6f3b02eb449f74db";

pub(crate) struct Recognizer {
    model: Session,
    dictionary: Vec<String>,
}
#[derive(Serialize)]
pub(crate) struct Pair<T> {
    left: T,
    right: T,
}
#[derive(Serialize)]
struct Confidence {
    kills: Option<f64>,
    deaths: Option<f64>,
    assists: Option<f64>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DetectedRow {
    id: String,
    side: &'static str,
    index: usize,
    nickname: String,
    kills: Option<i64>,
    deaths: Option<i64>,
    assists: Option<i64>,
    number_confidence: Confidence,
    confidence: f64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Recognized {
    score: Pair<Option<i64>>,
    score_confidence: Pair<Option<f64>>,
    rows: Vec<DetectedRow>,
    crop: Crop,
}
fn pinned(path: &Path, limit: u64, expected: &str) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > limit || format!("{:x}", Sha256::digest(&buffer)) != expected {
        return Err("unrecognized OCR asset".into());
    }
    Ok(buffer)
}
fn nickname(text: &str) -> String {
    let cleaned = text
        .split(|c: char| trim(c.encode_utf8(&mut [0_u8; 4])).is_empty())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    cleaned.trim_matches(['|', ',', ';', ':']).into()
}
fn as_counter(reading: Text) -> (Option<i64>, Option<f64>) {
    let value =
        axis_ocr_tensor::counters(&reading.text, 1).and_then(|values| values.first().copied());
    let confidence = value
        .is_some()
        .then_some(reading.confidence)
        .filter(|score| score.is_finite() && (0.0..=1.0).contains(score));
    (value, confidence)
}
impl Recognizer {
    pub(crate) fn new(library: &Path, assets: &Path) -> Result<Self> {
        if !library.is_absolute() || !library.is_file() {
            return Err("native ONNX library must be an existing absolute file".into());
        }
        let model_bytes = pinned(&assets.join("model.onnx"), 16 * 1024 * 1024, MODEL_SHA)?;
        let dictionary_bytes = pinned(&assets.join("dictionary.json"), 1_000_000, DICT_SHA)?;
        let dictionary: Vec<String> = serde_json::from_slice(&dictionary_bytes)?;
        if !(10..=100_000).contains(&dictionary.len())
            || dictionary
                .iter()
                .any(|d| d.is_empty() || d.encode_utf16().count() > 8)
        {
            return Err("invalid OCR dictionary".into());
        }
        let _ = ort::init_from(library)?.commit();
        let model = Session::builder()?
            .with_intra_threads(1)?
            .with_inter_threads(1)?
            .with_optimization_level(GraphOptimizationLevel::All)?
            .commit_from_memory(&model_bytes)?;
        if model.inputs().len() != 1 || model.outputs().is_empty() {
            return Err("unsupported OCR model signature".into());
        }
        Ok(Self { model, dictionary })
    }
    fn text(&mut self, image: &Image, region: Crop, kind: Kind) -> Result<Text> {
        let input = axis_ocr_tensor::prepare(image, region, kind)?;
        let inputs = Tensor::from_array((input.dims, input.data.into_boxed_slice()))?;
        let results = self.model.run(ort::inputs![inputs])?;
        let (shape, probabilities) = results[0].try_extract_tensor::<f32>()?;
        let [1, time, classes] = shape.as_ref() else {
            return Err("invalid OCR output tensor shape".into());
        };
        Ok(axis_ocr_tensor::decode(
            probabilities,
            usize::try_from(*time)?,
            usize::try_from(*classes)?,
            &self.dictionary,
        )?)
    }
    fn number(&mut self, image: &Image, region: Crop) -> Result<(Option<i64>, Option<f64>)> {
        Ok(as_counter(self.text(image, region, Kind::Number)?))
    }
    fn row(&mut self, image: &Image, row: Row) -> Result<DetectedRow> {
        let (kills, k) = self.number(image, row.kills)?;
        let (deaths, d) = self.number(image, row.deaths)?;
        let (assists, a) = self.number(image, row.assists)?;
        let name = self.text(image, row.name, Kind::Name)?;
        let confidence = if name.text.is_empty() {
            0.
        } else {
            name.confidence
        };
        Ok(DetectedRow {
            id: format!("{}:{}", row.side, row.index),
            side: row.side,
            index: row.index,
            nickname: nickname(&name.text),
            kills,
            deaths,
            assists,
            number_confidence: Confidence {
                kills: k,
                deaths: d,
                assists: a,
            },
            confidence,
        })
    }
    pub(crate) fn recognize(&mut self, image: &Image) -> Result<Recognized> {
        let crop =
            axis_ocr_layout::detect(image, false).ok_or("could not detect the Axis scoreboard")?;
        let regions = axis_ocr_layout::regions(crop).ok_or("invalid scoreboard regions")?;
        let (l, cl) = self.number(image, regions.score.left)?;
        let (r, cr) = self.number(image, regions.score.right)?;
        let rows = regions
            .rows
            .into_iter()
            .map(|row| self.row(image, row))
            .collect::<Result<Vec<_>>>()?;
        Ok(Recognized {
            score: Pair { left: l, right: r },
            score_confidence: Pair {
                left: cl,
                right: cr,
            },
            rows,
            crop,
        })
    }
}
pub(crate) fn run(args: &[String]) -> Result<Value> {
    let [library, assets] = args else {
        return Err("usage: recognize-axis-ocr <absolute ONNX library> <trusted model assets dir> < input.json".into());
    };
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
    let mut engine = Recognizer::new(Path::new(library), Path::new(assets))?;
    Ok(serde_json::to_value(engine.recognize(&image)?)?)
}
