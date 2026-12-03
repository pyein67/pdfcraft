//! The optional, self-contained Korean Portable backend.
use std::borrow::Cow;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::{Line, OcrError, Word};

pub(crate) fn bundled() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let models = exe.parent()?.join("models");
    let program = models.join(if cfg!(windows) { "tesseract.exe" } else { "tesseract" });
    let data = models.join("tessdata");
    (program.is_file() && data.join("kor.traineddata").is_file() && data.join("eng.traineddata").is_file()).then_some(program)
}

pub(crate) fn recognize(pixels: &[u8], width: u32, height: u32, language: &str) -> Result<Vec<Line>, OcrError> {
    let program = bundled().ok_or(OcrError::NoModels)?;
    let data = program.with_file_name("tessdata");
    let count = usize::try_from(u64::from(width) * u64::from(height)).map_err(failed)?;
    if count == 0 {
        return Err(OcrError::EmptyImage);
    }
    let luma = |r: u8, g: u8, b: u8| (u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) / 256;
    let gray: Cow<'_, [u8]> = if count == pixels.len() {
        Cow::Borrowed(pixels)
    } else if count.checked_mul(3) == Some(pixels.len()) {
        pixels.as_chunks::<3>().0.iter().map(|&[r, g, b]| luma(r, g, b) as u8).collect::<Vec<_>>().into()
    } else if count.checked_mul(4) == Some(pixels.len()) {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| ((luma(r, g, b) * u32::from(a) + 255 * u32::from(255 - a)) / 255) as u8)
            .collect::<Vec<_>>()
            .into()
    } else {
        return Err(failed("image dimensions do not match the supplied pixels"));
    };
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // Korean syllables in short lines can be split into tiny blocks by automatic layout.
    // Single-column layout still handles multiple lines and paragraphs of varied sizes.
    let segmentation = if language == "eng" { "3" } else { "4" };
    let mut child = command
        .current_dir(data)
        .args(["stdin", "stdout", "--tessdata-dir", ".", "-l", language, "--oem", "1", "--psm", segmentation, "-c", "tessedit_create_tsv=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let written = child.stdin.take().ok_or_else(|| std::io::Error::other("missing OCR input pipe")).and_then(|mut input| {
        write!(input, "P5\n{width} {height}\n255\n")?;
        input.write_all(&gray)
    });
    let output = child.wait_with_output().map_err(failed)?;
    if !output.status.success() {
        return Err(failed(String::from_utf8_lossy(&output.stderr).trim()));
    }
    written.map_err(failed)?;
    parse_tsv(&String::from_utf8(output.stdout).map_err(failed)?)
}

fn failed(error: impl std::fmt::Display) -> OcrError {
    OcrError::Recognize(error.to_string())
}

fn parse_tsv(tsv: &str) -> Result<Vec<Line>, OcrError> {
    let mut lines = Vec::new();
    let mut line = Line::default();
    let mut previous = None;
    for row in tsv.lines().skip(1) {
        if !row.starts_with("5\t") {
            continue;
        }
        let fields: Vec<_> = row.splitn(12, '\t').collect();
        let [_, page, block, paragraph, number, _, left, top, width, height, _, text] = fields.as_slice() else {
            return Err(failed("invalid Tesseract word row"));
        };
        let key = (*page, *block, *paragraph, *number);
        if previous != Some(key) && !line.words.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        previous = Some(key);
        let [x, y, w, h] =
            [left.parse::<u32>().map_err(failed)?, top.parse().map_err(failed)?, width.parse().map_err(failed)?, height.parse().map_err(failed)?];
        if !text.trim().is_empty() && w > 0 && h > 0 {
            line.words.push(Word { text: text.trim().into(), rect: [x as f32, y as f32, x.saturating_add(w) as f32, y.saturating_add(h) as f32] });
        }
    }
    if !line.words.is_empty() {
        lines.push(line);
    }
    Ok(lines)
}
