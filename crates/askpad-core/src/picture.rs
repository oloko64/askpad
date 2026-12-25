//! Reads the picture in a response, with limits for files that claim to be enormous.

use std::{io::Cursor, panic::catch_unwind, sync::Arc};

use image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits, RgbaImage,
    metadata::Orientation,
};

/// The longest side of a picture that is read.
const MAX_SIDE: u32 = 16_384;
const MAX_MEMORY: u64 = 256 * 1024 * 1024;
/// Larger pictures are kept in this size.
const MAX_KEPT_SIDE: u32 = 4096;

#[derive(Debug, Clone)]
pub struct Picture {
    /// For example "PNG".
    pub format: &'static str,
    /// The size in the file. There can be fewer pixels.
    pub width: u32,
    pub height: u32,
    pixels: Arc<RgbaImage>,
}

impl Picture {
    /// The number of columns and rows in [`Self::rgba`].
    pub fn pixel_size(&self) -> [usize; 2] {
        [self.pixels.width() as usize, self.pixels.height() as usize]
    }

    /// Four bytes for each pixel. The color is not multiplied by the opacity.
    pub fn rgba(&self) -> &[u8] {
        self.pixels.as_raw()
    }

    pub fn is_transparent(&self) -> bool {
        self.pixels.pixels().any(|pixel| pixel.0[3] < u8::MAX)
    }

    /// The same picture with at most `side` columns and rows.
    #[must_use]
    pub fn shrink(self, side: u32) -> Self {
        if self.pixels.width().max(self.pixels.height()) <= side {
            return self;
        }
        let pixels = DynamicImage::ImageRgba8(Arc::unwrap_or_clone(self.pixels));
        Self {
            pixels: Arc::new(pixels.thumbnail(side, side).into_rgba8()),
            ..self
        }
    }
}

/// Reads a picture. `None` if the bytes are something else. The first bytes decide and
/// not the header, because servers often send the wrong type.
pub fn read(bytes: &[u8], content_type: Option<&str>) -> Option<Result<Picture, String>> {
    let format = image::guess_format(bytes).ok()?;
    let name = match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Gif => "GIF",
        ImageFormat::WebP => "WebP",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Ico => "ICO",
        _ => return None,
    };
    // A bug in a decoder must not cost the user the whole response.
    let result = catch_unwind(|| decode(bytes, format, name))
        .unwrap_or_else(|_| Err(format!("The {name} image cannot be read")));
    // These start with so few fixed bytes that other data can look the same.
    let is_unsure = matches!(format, ImageFormat::Bmp | ImageFormat::Ico);
    let is_declared = content_type.is_some_and(|kind| {
        kind.get(..6)
            .is_some_and(|start| start.eq_ignore_ascii_case("image/"))
    });
    if result.is_err() && is_unsure && !is_declared {
        return None;
    }
    Some(result)
}

fn decode(bytes: &[u8], format: ImageFormat, name: &'static str) -> Result<Picture, String> {
    let describe = |error: ImageError| match error {
        ImageError::Limits(_) => format!("The {name} image is too large to show"),
        error => format!("The {name} image cannot be read: {error}"),
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_MEMORY);

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(describe)?;
    // `into_decoder` does not count the pixels themselves.
    limits.reserve(decoder.total_bytes()).map_err(describe)?;
    decoder.set_limits(limits).map_err(describe)?;

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (mut width, mut height) = decoder.dimensions();
    if matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    ) {
        std::mem::swap(&mut width, &mut height);
    }
    let mut pixels = DynamicImage::from_decoder(decoder).map_err(describe)?;
    if width.max(height) > MAX_KEPT_SIDE {
        pixels = pixels.thumbnail(MAX_KEPT_SIDE, MAX_KEPT_SIDE);
    }
    pixels.apply_orientation(orientation);
    Ok(Picture {
        format: name,
        width,
        height,
        pixels: Arc::new(pixels.into_rgba8()),
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use image::Rgba;

    use super::*;

    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);

    fn file(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let mut image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(width, height, RED));
        if format == ImageFormat::Jpeg {
            image = image.into_rgb8().into();
        }
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    fn picture(bytes: &[u8]) -> Picture {
        read(bytes, None).unwrap().unwrap()
    }

    fn error(bytes: &[u8]) -> String {
        read(bytes, Some("image/png")).unwrap().unwrap_err()
    }

    /// A PNG whose header says something else than its content.
    fn png_that_claims(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = file(1, 1, ImageFormat::Png);
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.sum().to_be_bytes());
        bytes
    }

    #[test]
    fn reads_every_format() {
        for (format, name) in [
            (ImageFormat::Png, "PNG"),
            (ImageFormat::Jpeg, "JPEG"),
            (ImageFormat::Gif, "GIF"),
            (ImageFormat::WebP, "WebP"),
            (ImageFormat::Bmp, "BMP"),
            (ImageFormat::Ico, "ICO"),
        ] {
            let picture = picture(&file(5, 3, format));
            assert_eq!(picture.format, name);
            assert_eq!((picture.width, picture.height), (5, 3), "{name}");
            assert_eq!(picture.pixel_size(), [5, 3], "{name}");
            assert!(picture.rgba()[0] > 250 && picture.rgba()[1] < 5, "{name}");
            assert!(!picture.is_transparent(), "{name}");
        }
    }

    #[test]
    fn other_data_is_no_picture() {
        for bytes in [
            &b""[..],
            b"\0\x01\x02",
            b"%PDF-1.7",
            b"BM\0\xff",
            b"\0\0\x01\0\xff",
        ] {
            assert!(read(bytes, None).is_none());
            assert!(read(bytes, Some("application/octet-stream")).is_none());
        }
        assert!(read(b"BM\0\xff", Some("Image/bmp")).unwrap().is_err());
    }

    #[test]
    fn damaged_files_give_a_reason() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let bytes = file(64, 64, format);
            let error = error(&bytes[..20]);
            assert!(error.contains("image cannot be read: "), "{error}");
        }
    }

    #[test]
    fn cut_or_changed_files_never_panic() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
            ImageFormat::Bmp,
            ImageFormat::Ico,
        ] {
            let bytes = file(9, 7, format);
            for index in 0..bytes.len() {
                let _ = decode(&bytes[..index], format, "");
                let mut changed = bytes.clone();
                changed[index] ^= 0xff;
                let _ = decode(&changed, format, "");
            }
        }
    }

    #[test]
    fn enormous_sizes_are_refused_at_once() {
        let start = Instant::now();
        for (width, height) in [
            (MAX_SIDE + 1, 1),
            (1, MAX_SIDE + 1),
            (MAX_SIDE, MAX_SIDE),
            (2_000_000_000, 2_000_000_000),
        ] {
            let error = error(&png_that_claims(width, height));
            assert_eq!(error, "The PNG image is too large to show");
        }
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn large_pictures_are_kept_smaller() {
        let picture = picture(&file(MAX_KEPT_SIDE * 2, 10, ImageFormat::Png));
        assert_eq!((picture.width, picture.height), (MAX_KEPT_SIDE * 2, 10));
        assert_eq!(picture.pixel_size(), [MAX_KEPT_SIDE as usize, 5]);

        let small = picture.shrink(1024);
        assert_eq!(small.width, MAX_KEPT_SIDE * 2);
        assert_eq!(small.pixel_size(), [1024, 1]);
        assert_eq!(small.shrink(2048).pixel_size(), [1024, 1]);
    }

    #[test]
    fn photos_are_turned_like_the_camera_says() {
        let mut bytes = file(5, 3, ImageFormat::Jpeg);
        // An EXIF block with only the orientation 6, which is a quarter turn.
        let exif = b"\xff\xe1\0\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        bytes.splice(2..2, exif.iter().copied());
        let picture = picture(&bytes);
        assert_eq!((picture.width, picture.height), (3, 5));
        assert_eq!(picture.pixel_size(), [3, 5]);
    }

    #[test]
    fn transparent_pictures_are_noticed() {
        let mut image = RgbaImage::from_pixel(2, 2, RED);
        image.put_pixel(1, 1, Rgba([0, 0, 0, 0]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        assert!(picture(&bytes.into_inner()).is_transparent());
    }
}
