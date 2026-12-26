use skypath_core::{FrameStreamRequest, SessionConfig, StreamRecvError, screencast};
use std::{
    env, fs,
    path::PathBuf,
    process,
    time::{Duration, Instant},
};

struct Args {
    display: u32,
    fps: u32,
    secs: u64,
    queue: usize,
    token_file: Option<PathBuf>,
}

fn usage() {
    eprintln!(
        "Usage: stream_bench [--display N] [--fps N] [--secs N] [--queue N] [--token-file PATH]\n\
         \n\
         Options:\n\
         \x20 --display N         Display index to stream (default: 0)\n\
         \x20 --fps N             Target max FPS (default: 60)\n\
         \x20 --secs N            Benchmark duration in seconds (default: 5)\n\
         \x20 --queue N           Subscriber bounded queue capacity (default: 4)\n\
         \x20 --token-file PATH   Load and persist portal restore token"
    );
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        display: 0,
        fps: 60,
        secs: 5,
        queue: 4,
        token_file: None,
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
            "--fps" => {
                let val = it.next().ok_or("missing value for --fps")?;
                args.fps = val
                    .parse()
                    .map_err(|_| format!("invalid --fps value: {val}"))?;
            }
            "--secs" => {
                let val = it.next().ok_or("missing value for --secs")?;
                args.secs = val
                    .parse()
                    .map_err(|_| format!("invalid --secs value: {val}"))?;
            }
            "--queue" => {
                let val = it.next().ok_or("missing value for --queue")?;
                args.queue = val
                    .parse()
                    .map_err(|_| format!("invalid --queue value: {val}"))?;
            }
            "--token-file" => {
                let val = it.next().ok_or("missing value for --token-file")?;
                args.token_file = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if args.secs == 0 {
        return Err("--secs must be >= 1".into());
    }
    Ok(args)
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

    let config = SessionConfig::screencast().with_max_fps(args.fps);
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

    let request = FrameStreamRequest::new(args.display)
        .with_max_fps(args.fps)
        .with_queue_capacity(args.queue);
    let sub = backend.subscribe_frames(request)?;

    let start = Instant::now();
    let deadline = start + Duration::from_secs(args.secs);
    let mut last_report = start;
    let mut last_arrival: Option<Instant> = None;
    let mut received: u64 = 0;
    let mut interval_count: u64 = 0;
    let mut interval_sum = Duration::ZERO;
    let mut interval_min = Duration::MAX;
    let mut interval_max = Duration::ZERO;
    let mut shape: Option<(u32, u32, skypath_core::PixelFormat)> = None;
    let mut closed = false;

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let wait = deadline
            .saturating_duration_since(now)
            .min(Duration::from_secs(1));
        match sub.recv_timeout(wait) {
            Ok(frame) => {
                received += 1;
                shape.get_or_insert((
                    frame.frame.width(),
                    frame.frame.height(),
                    frame.frame.format(),
                ));
                if let Some(prev) = last_arrival {
                    let dt = frame.arrived_at.saturating_duration_since(prev);
                    interval_count += 1;
                    interval_sum += dt;
                    interval_min = interval_min.min(dt);
                    interval_max = interval_max.max(dt);
                }
                last_arrival = Some(frame.arrived_at);
            }
            Err(StreamRecvError::Timeout) => {}
            Err(StreamRecvError::Closed) => {
                closed = true;
                break;
            }
        }
        let now = Instant::now();
        if now.duration_since(last_report) >= Duration::from_secs(1) {
            let elapsed = now.duration_since(start).as_secs_f64();
            let stats = sub.stats();
            println!(
                "[{elapsed:4.1}s] received={received} fps={:.1} dropped={}",
                received as f64 / elapsed.max(0.001),
                stats.dropped,
            );
            last_report = now;
        }
    }

    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let stats = sub.stats();
    let fps = received as f64 / elapsed;
    let shape_desc = match shape {
        Some((w, h, fmt)) => format!("{w}x{h} {fmt:?}"),
        None => "no frames".into(),
    };
    let interval_desc = if interval_count > 0 {
        let min_ms = interval_min.as_secs_f64() * 1000.0;
        let avg_ms = (interval_sum.as_secs_f64() * 1000.0) / interval_count as f64;
        let max_ms = interval_max.as_secs_f64() * 1000.0;
        format!("min={min_ms:.2}ms avg={avg_ms:.2}ms max={max_ms:.2}ms")
    } else {
        "n/a".into()
    };

    println!(
        "summary: display={} shape=({shape_desc}) elapsed={elapsed:.2}s received={received} fps={fps:.2} dropped={} interval=({interval_desc}){}",
        args.display,
        stats.dropped,
        if closed { " [closed]" } else { "" },
    );
    Ok(())
}
