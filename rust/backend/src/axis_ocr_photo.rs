use base64::{Engine as _, engine::general_purpose::STANDARD};
use libloading::Library;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    io::Read,
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    slice,
    sync::{Mutex, OnceLock},
};
const MAX_IMAGE: usize = 10 * 1024 * 1024;
const MAX_PIXELS: usize = 24_000_000;
const MAX_BASE64: usize = MAX_IMAGE.div_ceil(3) * 4;
const RGB16: c_int = 25;
const SRGB: c_int = 22;
const CMYK: c_int = 15;
const LABS: c_int = 21;
const GREY16: c_int = 26;
const FAIL_ON_ERROR: c_int = 2;
const PNG_FILTER_NONE: c_int = 8;

type Pointer = *mut c_void;
type Load = unsafe extern "C" fn(*const c_void, usize, *const c_char, ...) -> Pointer;
type Autoro = unsafe extern "C" fn(Pointer, *mut Pointer, ...) -> c_int;
type Colour = unsafe extern "C" fn(Pointer, *mut Pointer, c_int, ...) -> c_int;
type Profile = unsafe extern "C" fn(Pointer, *mut Pointer, *const c_char, ...) -> c_int;
type Save = unsafe extern "C" fn(Pointer, *mut Pointer, *mut usize, ...) -> c_int;
type Property = unsafe extern "C" fn(Pointer) -> c_int;
type Release = unsafe extern "C" fn(Pointer);
type Format = unsafe extern "C" fn(*const c_void, usize) -> *const c_char;

struct Api {
    _library: Library,
    file: PathBuf,
    load: Load,
    rotate: Autoro,
    colour: Colour,
    profile: Profile,
    save: Save,
    format: Format,
    width: Property,
    height: Property,
    pages: Property,
    has_alpha: Property,
    bands: Property,
    pixel_format: Property,
    add_alpha: Autoro,
    pixel_memory: unsafe extern "C" fn(Pointer, *mut usize) -> Pointer,
    thumbnail: unsafe extern "C" fn(Pointer, *mut Pointer, c_int, ...) -> c_int,
    interpretation: Property,
    has_property: unsafe extern "C" fn(Pointer, *const c_char) -> usize,
    unref: Release,
    free: Release,
    clear: unsafe extern "C" fn(),
}
static OPEN: OnceLock<Api> = OnceLock::new();
static INITIALIZE: Mutex<()> = Mutex::new(());
#[derive(Debug)]
pub(crate) enum PhotoError {
    Invalid,
    TooLarge,
    Unavailable,
}
impl std::fmt::Display for PhotoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid AXIS match photo",
            Self::TooLarge => "AXIS match photo exceeds byte limit",
            Self::Unavailable => "verified libvips 8.18.7 is unavailable",
        })
    }
}
impl std::error::Error for PhotoError {}
type Result<T> = std::result::Result<T, PhotoError>;
struct Image<'a> {
    ptr: NonNull<c_void>,
    api: &'a Api,
}
impl Image<'_> {
    fn ptr(&self) -> Pointer {
        self.ptr.as_ptr()
    }
}
impl Drop for Image<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.api.unref)(self.ptr());
        }
    }
}
struct Bytes<'a> {
    ptr: NonNull<c_void>,
    api: &'a Api,
}
impl Drop for Bytes<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.api.free)(self.ptr.as_ptr());
        }
    }
}
pub(crate) struct Photo {
    pub(crate) revision: String,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) bytes: Vec<u8>,
}
impl Api {
    fn open(path: &Path) -> Result<&'static Api> {
        if !path.is_absolute() {
            return Err(PhotoError::Unavailable);
        }
        let file = path.canonicalize().map_err(|_| PhotoError::Unavailable)?;
        let _init = INITIALIZE.lock().map_err(|_| PhotoError::Unavailable)?;
        if let Some(api) = OPEN.get() {
            return (api.file == file)
                .then_some(api)
                .ok_or(PhotoError::Unavailable);
        }
        // Only a trusted operator selects this process-level library. Hold it
        // loaded for the life of the process; no dlclose while vips owns objects.
        let library = unsafe { Library::new(&file) }.map_err(|_| PhotoError::Unavailable)?;
        fn sym<T: Copy>(library: &Library, name: &[u8]) -> Result<T> {
            // The symbols and ABI match libvips 8.18.7 and the glib shipped with it.
            unsafe {
                library
                    .get::<T>(name)
                    .map(|p| *p)
                    .map_err(|_| PhotoError::Unavailable)
            }
        }
        let version = sym::<unsafe extern "C" fn(c_int) -> c_int>(&library, b"vips_version\0")?;
        if unsafe { [version(0), version(1), version(2)] } != [8, 18, 7] {
            return Err(PhotoError::Unavailable);
        }
        let init = sym::<unsafe extern "C" fn(*const c_char) -> c_int>(&library, b"vips_init\0")?;
        let cache = sym::<unsafe extern "C" fn(c_int)>(&library, b"vips_cache_set_max\0")?;
        let concurrency = sym::<unsafe extern "C" fn(c_int)>(&library, b"vips_concurrency_set\0")?;
        let api = Self {
            file,
            load: sym(&library, b"vips_image_new_from_buffer\0")?,
            rotate: sym(&library, b"vips_autorot\0")?,
            colour: sym(&library, b"vips_colourspace\0")?,
            profile: sym(&library, b"vips_icc_transform\0")?,
            save: sym(&library, b"vips_pngsave_buffer\0")?,
            format: sym(&library, b"vips_foreign_find_load_buffer\0")?,
            width: sym(&library, b"vips_image_get_width\0")?,
            height: sym(&library, b"vips_image_get_height\0")?,
            pages: sym(&library, b"vips_image_get_n_pages\0")?,
            has_alpha: sym(&library, b"vips_image_hasalpha\0")?,
            bands: sym(&library, b"vips_image_get_bands\0")?,
            pixel_format: sym(&library, b"vips_image_get_format\0")?,
            add_alpha: sym(&library, b"vips_addalpha\0")?,
            pixel_memory: sym(&library, b"vips_image_write_to_memory\0")?,
            thumbnail: sym(&library, b"vips_thumbnail_image\0")?,
            interpretation: sym(&library, b"vips_image_get_interpretation\0")?,
            has_property: sym(&library, b"vips_image_get_typeof\0")?,
            unref: sym(&library, b"g_object_unref\0")?,
            free: sym(&library, b"g_free\0")?,
            clear: sym(&library, b"vips_error_clear\0")?,
            _library: library,
        };
        // Initialization, level caps and no-operation cache are process-wide.
        // Dropping VipsImage objects then cannot leave a cached reference to caller-owned bytes.
        unsafe {
            if init(c"tarkov-axis-ocr".as_ptr()) != 0 {
                return Err(PhotoError::Unavailable);
            }
            cache(0);
            concurrency(1);
        }
        OPEN.set(api).map_err(|_| PhotoError::Unavailable)?;
        OPEN.get().ok_or(PhotoError::Unavailable)
    }
    fn image(&self, pointer: Pointer) -> Result<Image<'_>> {
        let ptr = NonNull::new(pointer).ok_or_else(|| self.invalid())?;
        Ok(Image { ptr, api: self })
    }
    fn invalid(&self) -> PhotoError {
        unsafe {
            (self.clear)();
        }
        PhotoError::Invalid
    }
    fn require_image_size(&self, image: &Image) -> Result<(usize, usize)> {
        let width = usize::try_from(unsafe { (self.width)(image.ptr()) })
            .map_err(|_| PhotoError::Invalid)?;
        let height = usize::try_from(unsafe { (self.height)(image.ptr()) })
            .map_err(|_| PhotoError::Invalid)?;
        if width == 0 || height == 0 || width.checked_mul(height).is_none_or(|n| n > MAX_PIXELS) {
            return Err(PhotoError::Invalid);
        }
        Ok((width, height))
    }
    fn normalize(&self, input: &[u8]) -> Result<Photo> {
        let end = ptr::null::<c_char>();
        let data = input.as_ptr().cast::<c_void>();
        // Allow PNG, JPEG and WebP only; SVG, other active containers and arbitrary image loaders are excluded.
        // The entire caller-owned buffer outlives every dependent C image below.
        let format = unsafe { (self.format)(data, input.len()) };
        if format.is_null()
            || !matches!(
                unsafe { CStr::from_ptr(format) }.to_bytes(),
                b"VipsForeignLoadPngBuffer"
                    | b"VipsForeignLoadJpegBuffer"
                    | b"VipsForeignLoadWebpBuffer"
            )
        {
            return Err(self.invalid());
        }
        let image = self.image(unsafe {
            (self.load)(
                data,
                input.len(),
                c"".as_ptr(),
                c"fail-on".as_ptr(),
                FAIL_ON_ERROR,
                end,
            )
        })?;
        self.require_image_size(&image)?;
        if unsafe { (self.pages)(image.ptr()) } != 1 {
            return Err(PhotoError::Invalid);
        }
        let mut rotated = ptr::null_mut();
        if unsafe { (self.rotate)(image.ptr(), &mut rotated, end) } != 0 {
            return Err(self.invalid());
        }
        let rotated = self.image(rotated)?;
        let interpretation = unsafe { (self.interpretation)(rotated.ptr()) };
        let native_profile = if interpretation == RGB16 {
            c"p3"
        } else {
            c"srgb"
        };
        let depth = if matches!(interpretation, RGB16 | GREY16) {
            16
        } else {
            8
        };
        let mut profiled = ptr::null_mut();
        let embedded =
            unsafe { (self.has_property)(rotated.ptr(), c"icc-profile-data".as_ptr()) } != 0;
        if embedded && !matches!(interpretation, LABS | GREY16) {
            let rc = unsafe {
                (self.profile)(
                    rotated.ptr(),
                    &mut profiled,
                    native_profile.as_ptr(),
                    c"embedded".as_ptr(),
                    1_i32,
                    c"depth".as_ptr(),
                    depth,
                    c"intent".as_ptr(),
                    0_i32,
                    end,
                )
            };
            if rc != 0 {
                let _ = self.invalid();
                profiled = ptr::null_mut();
            }
        } else if interpretation == CMYK {
            let rc = unsafe {
                (self.profile)(
                    rotated.ptr(),
                    &mut profiled,
                    native_profile.as_ptr(),
                    c"input_profile".as_ptr(),
                    c"cmyk".as_ptr(),
                    c"intent".as_ptr(),
                    0_i32,
                    end,
                )
            };
            if rc != 0 {
                return Err(self.invalid());
            }
        }
        let profile = NonNull::new(profiled).map(|ptr| Image { ptr, api: self });
        let source = profile.as_ref().unwrap_or(&rotated);
        let mode = SRGB;
        let mut colored = ptr::null_mut();
        if unsafe { (self.colour)(source.ptr(), &mut colored, mode, end) } != 0 {
            return Err(self.invalid());
        }
        let colored = self.image(colored)?;
        let (width, height) = self.require_image_size(&colored)?;
        let mut png = ptr::null_mut();
        let mut length = 0_usize;
        let rc = unsafe {
            (self.save)(
                colored.ptr(),
                &mut png,
                &mut length,
                c"keep".as_ptr(),
                0_i32,
                c"interlace".as_ptr(),
                0_i32,
                c"compression".as_ptr(),
                6_i32,
                c"filter".as_ptr(),
                PNG_FILTER_NONE,
                c"palette".as_ptr(),
                0_i32,
                c"Q".as_ptr(),
                100_i32,
                c"effort".as_ptr(),
                7_i32,
                c"bitdepth".as_ptr(),
                8_i32,
                c"dither".as_ptr(),
                1.0_f64,
                end,
            )
        };
        if rc != 0 {
            return Err(self.invalid());
        }
        let buffer = Bytes {
            ptr: NonNull::new(png).ok_or(PhotoError::Invalid)?,
            api: self,
        };
        if length > MAX_IMAGE {
            return Err(PhotoError::TooLarge);
        }
        if length == 0 {
            return Err(PhotoError::Invalid);
        }
        let bytes =
            unsafe { slice::from_raw_parts(buffer.ptr.as_ptr().cast::<u8>(), length) }.to_vec();
        let revision = format!("{:x}", Sha256::digest(&bytes));
        Ok(Photo {
            width,
            height,
            revision,
            bytes,
        })
    }
}
pub(crate) fn normalize(path: &Path, encoded: &str) -> Result<Photo> {
    if encoded.len() > MAX_BASE64 {
        return Err(PhotoError::TooLarge);
    }
    if encoded.is_empty() || !encoded.len().is_multiple_of(4) {
        return Err(PhotoError::Invalid);
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| PhotoError::Invalid)?;
    if bytes.len() > MAX_IMAGE {
        return Err(PhotoError::TooLarge);
    }
    if STANDARD.encode(&bytes) != encoded {
        return Err(PhotoError::Invalid);
    }
    Api::open(path)?.normalize(&bytes)
}
pub(crate) fn run(args: &[String]) -> std::result::Result<Value, Box<dyn std::error::Error>> {
    let [path] = args else {
        return Err(
            "usage: normalize-axis-photo <absolute verified libvips path> < base64-input".into(),
        );
    };
    let buffer = read_photo_input()?;
    let result = normalize(Path::new(path), &buffer)?;
    Ok(
        json!({"width":result.width,"height":result.height,"revision":result.revision,"data":STANDARD.encode(result.bytes)}),
    )
}

#[cfg(feature = "axis-ocr-onnx")]
pub(crate) fn rgba(path: &Path, photo: &Photo) -> Result<Vec<u8>> {
    Ok(Api::open(path)?.pixels(photo, false)?.2)
}

pub(crate) fn capture(path: &Path, encoded: &str) -> Result<Option<Photo>> {
    let photo = normalize(path, encoded)?;
    let (width, height, data) = Api::open(path)?.pixels(&photo, true)?;
    let preview = crate::axis_ocr_tensor::Image {
        width,
        height,
        data: &data,
    };
    Ok(crate::axis_ocr_layout::detect(&preview, true)
        .is_some()
        .then_some(photo))
}

impl Api {
    fn pixels(&self, photo: &Photo, preview: bool) -> Result<(usize, usize, Vec<u8>)> {
        let end = ptr::null::<c_char>();
        let image = self.image(unsafe {
            (self.load)(
                photo.bytes.as_ptr().cast(),
                photo.bytes.len(),
                c"".as_ptr(),
                c"fail-on".as_ptr(),
                FAIL_ON_ERROR,
                end,
            )
        })?;
        let (width, height) = self.require_image_size(&image)?;
        if width != photo.width
            || height != photo.height
            || unsafe { (self.pages)(image.ptr()) } != 1
        {
            return Err(PhotoError::Invalid);
        }
        let thumb = if preview && (width > 1600 || height > 1000) {
            let mut out = ptr::null_mut();
            if unsafe {
                (self.thumbnail)(
                    image.ptr(),
                    &mut out,
                    1600,
                    c"height".as_ptr(),
                    1000_i32,
                    c"size".as_ptr(),
                    2_i32,
                    end,
                )
            } != 0
            {
                return Err(self.invalid());
            }
            Some(self.image(out)?)
        } else {
            None
        };
        let source = thumb.as_ref().unwrap_or(&image);
        let (width, height) = self.require_image_size(source)?;
        if preview && (width > 1600 || height > 1000) {
            return Err(PhotoError::Invalid);
        }
        let mut colored = ptr::null_mut();
        if unsafe { (self.colour)(source.ptr(), &mut colored, SRGB, end) } != 0 {
            return Err(self.invalid());
        }
        let colored = self.image(colored)?;
        let alpha = if unsafe { (self.has_alpha)(colored.ptr()) } == 0 {
            let mut out = ptr::null_mut();
            if unsafe { (self.add_alpha)(colored.ptr(), &mut out, end) } != 0 {
                return Err(self.invalid());
            }
            Some(self.image(out)?)
        } else {
            None
        };
        let rgba = alpha.as_ref().unwrap_or(&colored);
        // No arbitrary Vips format reaches the Vec; only the four UCHAR planes of our normalized PNG.
        if unsafe { (self.bands)(rgba.ptr()) } != 4
            || unsafe { (self.pixel_format)(rgba.ptr()) } != 0
        {
            return Err(PhotoError::Invalid);
        }
        let mut length = 0_usize;
        let output = unsafe { (self.pixel_memory)(rgba.ptr(), &mut length) };
        let bytes = Bytes {
            ptr: NonNull::new(output).ok_or_else(|| self.invalid())?,
            api: self,
        };
        if length != width * height * 4 {
            return Err(PhotoError::Invalid);
        }
        // vips owns the allocated memory until Bytes drops, so copy before release.
        let bytes =
            unsafe { slice::from_raw_parts(bytes.ptr.as_ptr().cast::<u8>(), length) }.to_vec();
        Ok((width, height, bytes))
    }
}

pub(crate) fn read_photo_input() -> std::result::Result<String, Box<dyn std::error::Error>> {
    let mut buffer = String::new();
    std::io::stdin()
        .take((MAX_BASE64 + 1) as u64)
        .read_to_string(&mut buffer)?;
    Ok(buffer)
}
