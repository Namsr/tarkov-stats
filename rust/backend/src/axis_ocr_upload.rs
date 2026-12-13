use crate::{
    axis_ocr_onnx::{Recognized, Recognizer},
    axis_ocr_photo::{self, Photo},
    axis_ocr_tensor::Image,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(crate) fn upload(
    vips: &Path,
    model: &mut Recognizer,
    encoded: &str,
) -> Result<(Photo, Recognized)> {
    let photo = axis_ocr_photo::normalize(vips, encoded)?;
    let pixels = axis_ocr_photo::rgba(vips, &photo)?;
    let source = Image {
        width: photo.width,
        height: photo.height,
        data: &pixels,
    };
    let read = model.recognize(&source)?;
    Ok((photo, read))
}
pub(crate) fn run(args: &[String]) -> Result<Value> {
    let [vips, onnx, assets] = args else {
        return Err("usage: recognize-axis-upload <absolute libvips> <absolute ONNX Runtime> <trusted model assets dir> < base64-input".into());
    };
    let input = axis_ocr_photo::read_photo_input()?;
    let mut model = Recognizer::new(Path::new(onnx), Path::new(assets))?;
    let (photo, result) = upload(Path::new(vips), &mut model, &input)?;
    Ok(
        json!({"photo":{"width":photo.width,"height":photo.height,"revision":photo.revision,"data":STANDARD.encode(&photo.bytes)},
        "result":result}),
    )
}
