use super::*;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 16_777_216;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

struct ImageInfo {
    demuxer: &'static str,
    dimensions: (u32, u32),
}

pub(super) struct Png {
    pub data: Vec<u8>,
    pub width: i32,
    pub height: i32,
}

fn invalid_image() -> Error {
    bad(
        "L’image est illisible ou son format est incompatible. Choisissez une image PNG, JPEG ou WebP.",
    )
}

fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if !data.starts_with(PNG_SIGNATURE) || data.get(8..16)? != b"\x00\x00\x00\x0dIHDR" {
        return None;
    }
    Some((
        u32::from_be_bytes(data.get(16..20)?.try_into().ok()?),
        u32::from_be_bytes(data.get(20..24)?.try_into().ok()?),
    ))
}

fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let mut segments = data.strip_prefix(b"\xff\xd8")?;
    while !segments.is_empty() {
        segments = segments.strip_prefix(b"\xff")?;
        while let Some(tail) = segments.strip_prefix(b"\xff") {
            segments = tail;
        }
        let (&kind, remainder) = segments.split_first()?;
        if matches!(kind, 0x00 | 0xd8..=0xda) {
            return None;
        }
        let size = usize::from(u16::from_be_bytes(remainder.get(..2)?.try_into().ok()?));
        if size < 2 {
            return None;
        }
        let segment = remainder.get(..size)?;
        if matches!(kind, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let height = u16::from_be_bytes(segment.get(3..5)?.try_into().ok()?);
            let width = u16::from_be_bytes(segment.get(5..7)?.try_into().ok()?);
            return Some((u32::from(width), u32::from(height)));
        }
        segments = remainder.get(size..)?;
    }
    None
}

fn webp_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if !data.starts_with(b"RIFF") || data.get(8..12)? != b"WEBP" {
        return None;
    }
    let file_size = usize::try_from(u32::from_le_bytes(data.get(4..8)?.try_into().ok()?)).ok()?;
    if file_size.checked_add(8)? != data.len() {
        return None;
    }
    let size = usize::try_from(u32::from_le_bytes(data.get(16..20)?.try_into().ok()?)).ok()?;
    let payload = data.get(20..20usize.checked_add(size)?)?;
    match data.get(12..16)? {
        b"VP8X" if payload.len() == 10 && payload[0] & 0x02 == 0 => {
            let width = u32::from_le_bytes([payload[4], payload[5], payload[6], 0]) + 1;
            let height = u32::from_le_bytes([payload[7], payload[8], payload[9], 0]) + 1;
            Some((width, height))
        }
        b"VP8L" if *payload.first()? == 0x2f => {
            let bits = u32::from_le_bytes(payload.get(1..5)?.try_into().ok()?);
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8 " if payload.first()? & 1 == 0 && payload.get(3..6)? == b"\x9d\x01\x2a" => {
            let width = u16::from_le_bytes(payload.get(6..8)?.try_into().ok()?) & 0x3fff;
            let height = u16::from_le_bytes(payload.get(8..10)?.try_into().ok()?) & 0x3fff;
            Some((u32::from(width), u32::from(height)))
        }
        _ => None,
    }
}

fn dimensions_allowed((width, height): (u32, u32)) -> bool {
    (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && width * height <= MAX_PIXELS
}

fn image_info(data: &[u8]) -> Result<ImageInfo, Error> {
    let (demuxer, dimensions) = if data.starts_with(PNG_SIGNATURE) {
        ("png_pipe", png_dimensions(data))
    } else if data.starts_with(b"\xff\xd8") {
        ("jpeg_pipe", jpeg_dimensions(data))
    } else {
        ("webp_pipe", webp_dimensions(data))
    };
    let dimensions = dimensions.ok_or_else(invalid_image)?;
    if !dimensions_allowed(dimensions) {
        return Err(bad(
            "L’image doit mesurer au maximum 4 096 pixels de chaque côté.",
        ));
    }
    Ok(ImageInfo {
        demuxer,
        dimensions,
    })
}

/// Keep only pixel-critical PNG chunks. Encoders may emit ancillary metadata
/// from stream side data even when container metadata mapping is disabled.
fn strip_ancillary_chunks(mut png: Vec<u8>) -> Result<Vec<u8>, Error> {
    let mut read = PNG_SIGNATURE.len();
    let mut write = read;
    while let Some(header) = png.get(read..read + 8) {
        let length = u32::from_be_bytes(header[..4].try_into().expect("chunk length")) as usize;
        let end = read
            .checked_add(length)
            .and_then(|offset| offset.checked_add(12))
            .filter(|offset| *offset <= png.len())
            .ok_or_else(invalid_image)?;
        let chunk = &header[4..8];
        let keep = matches!(chunk, b"IHDR" | b"IDAT" | b"IEND");
        let done = chunk == b"IEND";
        if keep {
            if write != read {
                png.copy_within(read..end, write);
            }
            write += end - read;
        }
        if done {
            png.truncate(write);
            return Ok(png);
        }
        read = end;
    }
    Err(invalid_image())
}

pub(super) async fn sanitize(input: &[u8]) -> Result<Png, Error> {
    let info = image_info(input)?;
    let mut child = Command::new("/usr/bin/ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-max_alloc",
            "100663296",
            "-filter_threads",
            "1",
            "-protocol_whitelist",
            "pipe",
            "-f",
            info.demuxer,
            "-threads",
            "1",
            "-max_pixels",
            "20000000",
            "-noautorotate",
            "-err_detect",
            "explode",
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-frames:v",
            "1",
            "-an",
            "-sn",
            "-dn",
            "-fflags",
            "+bitexact",
            "-flags:v",
            "+bitexact",
            "-c:v",
            "png",
            "-pix_fmt",
            "rgba",
            "-compression_level",
            "6",
            "-threads",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Le traitement des images est temporairement indisponible.".into(),
            )
        })?;
    let mut stdin = child
        .stdin
        .take()
        .expect("le traitement reçoit une entrée pipée");
    let stdout = child
        .stdout
        .take()
        .expect("le traitement émet une sortie pipée");
    let process = async {
        let write = async move { stdin.write_all(input).await };
        let read = async move {
            let mut png = Vec::new();
            stdout
                .take((MAX_IMAGE_BYTES + 1) as u64)
                .read_to_end(&mut png)
                .await?;
            Ok::<_, std::io::Error>(png)
        };
        let (written, png) = tokio::join!(write, read);
        let png = png.map_err(|_| invalid_image())?;
        if png.len() > MAX_IMAGE_BYTES {
            return Err(bad("L’image préparée dépasse 8 Mio. Réduisez sa taille."));
        }
        if written.is_err_and(|e| e.kind() != std::io::ErrorKind::BrokenPipe) {
            return Err(invalid_image());
        }
        let status = child.wait().await.map_err(|_| invalid_image())?;
        if !status.success() {
            return Err(invalid_image());
        }
        let (width, height) = png_dimensions(&png)
            .filter(|dimensions| *dimensions == info.dimensions)
            .ok_or_else(invalid_image)?;
        Ok(Png {
            data: strip_ancillary_chunks(png)?,
            width: width as i32,
            height: height as i32,
        })
    };
    tokio::time::timeout(Duration::from_secs(8), process)
        .await
        .map_err(|_| bad("L’image a demandé trop de temps à traiter. Réduisez sa taille."))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    const SOURCE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAAHnRFWHREZXNjcmlwdGlvbgBET05ORUVfUFJJVkVFX1RFU1TBFFX6AAAADklEQVR4nGNgYGD4DwIADvoE/EWwHYsAAAAASUVORK5CYII=";
    const SOURCE_JPEG: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAABAAIDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAf/xAAaEAEAAQUAAAAAAAAAAAAAAAAABgIEN3Wz/8QAFAEBAAAAAAAAAAAAAAAAAAAAAP/EABQRAQAAAAAAAAAAAAAAAAAAAAD/2gAMAwEAAhEDEQA/AK/BMeRrVWvKkAH/2Q==";
    const SOURCE_WEBP: &str =
        "UklGRjIAAABXRUJQVlA4ICYAAACQAQCdASoCAAEAAgA0JaQAAudZtgAA/vVj/4R+/+Yz/+wfYAAAAA==";

    #[tokio::test]
    #[ignore = "le test d’intégration du codec requiert /usr/bin/ffmpeg"]
    async fn reencodes_allowed_formats_and_drops_source_metadata() {
        for source in [SOURCE_PNG, SOURCE_JPEG, SOURCE_WEBP] {
            let input = STANDARD.decode(source).unwrap();
            let output = sanitize(&input)
                .await
                .unwrap_or_else(|e| panic!("conversion refusée {}: {}", e.0, e.1));
            assert_eq!((output.width, output.height), (2, 1));
            assert!(
                !output
                    .data
                    .windows(b"DONNEE_PRIVEE_TEST".len())
                    .any(|w| w == b"DONNEE_PRIVEE_TEST")
            );
            assert!(
                !output
                    .data
                    .windows(4)
                    .any(|w| w == b"tEXt" || w == b"eXIf" || w == b"iCCP" || w == b"pHYs")
            );
        }
    }

    #[test]
    fn rejects_non_images_and_excessive_dimensions_before_decoding() {
        assert!(image_info(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
        let mut oversized = STANDARD.decode(SOURCE_PNG).unwrap();
        oversized[16..20].copy_from_slice(&4097_u32.to_be_bytes());
        assert!(image_info(&oversized).is_err());
        assert_eq!(
            image_info(&STANDARD.decode(SOURCE_PNG).unwrap())
                .map(|i| i.dimensions)
                .ok(),
            Some((2, 1))
        );
    }
}
