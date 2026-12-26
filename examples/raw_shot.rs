use skypath_core::{CursorMode, PixelFormat, RawCaptureRequest, SessionConfig, screencast};
use std::{
    env,
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process,
};

struct Args {
    display: u32,
    token_file: Option<PathBuf>,
    cursor: bool,
    out: Option<PathBuf>,
}

fn usage() {
    eprintln!(
        "Usage: raw_shot [--display N] [--token-file PATH] [--cursor] [--out PATH.ppm]\n\
         \n\
         Options:\n\
         \x20 --display N         Display index to capture (default: 0)\n\
         \x20 --token-file PATH   Load and persist portal restore token\n\
         \x20 --cursor            Embed cursor into captured frame\n\
         \x20 --out PATH.ppm      Write binary PPM (P6) image to PATH"
    );
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        display: 0,
        token_file: None,
        cursor: false,
        out: None,
    };
    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                usage();
                process::exit(0);
            }
            "--display" => {
                let val = it.next().ok_or("missing value for --display")?;
                args.display = val
                    .parse()
                    .map_err(|_| format!("invalid --display value: {val}"))?;
            }
            "--token-file" => {
                let val = it.next().ok_or("missing value for --token-file")?;
                args.token_file = Some(PathBuf::from(val));
            }
            "--cursor" => args.cursor = true,
            "--out" => {
                let val = it.next().ok_or("missing value for --out")?;
                args.out = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn write_ppm(
    path: &Path,
    width: u32,
    height: u32,
    format: PixelFormat,
    pixels: &[u8],
) -> std::io::Result<usize> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    let header = format!("P6\n{width} {height}\n255\n");
    writer.write_all(header.as_bytes())?;
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    match format {
        PixelFormat::Bgra | PixelFormat::Bgrx => {
            for &[b, g, r, _] in pixels.as_chunks::<4>().0 {
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        PixelFormat::Rgba | PixelFormat::Rgbx => {
            for &[r, g, b, _] in pixels.as_chunks::<4>().0 {
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
    }
    writer.write_all(&rgb)?;
    writer.flush()?;
    Ok(header.len() + rgb.len())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("error: {err}");
            usage();
            process::exit(2);
        }
    };

    let cursor_mode = if args.cursor {
        CursorMode::Embedded
    } else {
        CursorMode::Hidden
    };
    let config = SessionConfig::screencast().with_cursor_mode(cursor_mode);
    let backend = screencast(config)?;

    if let Some(token_path) = &args.token_file {
        if let Ok(token) = fs::read_to_string(token_path) {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                backend.set_restore_token(trimmed.to_owned())?;
            }
        }
        let save_path = token_path.clone();
        backend.on_restore_token(Box::new(move |token| {
            if let Some(parent) = save_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&save_path, token);
        }))?;
    }

    let shot = backend.capture_raw(RawCaptureRequest {
        display: args.display,
        crop: None,
        keep_frame: None,
    })?;
    let raw = &shot.frame;
    println!(
        "display={} frame_id={} rect=({},{} {}x{}) physical={}x{} stride={} format={:?} zero_copy={} capture_ms={:.2} captured_at_ms={}",
        args.display,
        shot.frame_id,
        shot.rect.x,
        shot.rect.y,
        shot.rect.width,
        shot.rect.height,
        raw.width(),
        raw.height(),
        raw.stride(),
        raw.format(),
        raw.is_zero_copy(),
        shot.capture_ms,
        shot.captured_at_ms,
    );

    if let Some(out) = &args.out {
        let written = write_ppm(out, raw.width(), raw.height(), raw.format(), raw.pixels())?;
        println!("wrote {} ({written} bytes)", out.display());
    }
    Ok(())
}
