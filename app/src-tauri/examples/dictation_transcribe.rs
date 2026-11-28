//! Exercise the real local inference engine without a webview or microphone.
//! cargo run -p noli-app --example dictation_transcribe -- model.gguf speech.wav
//! Add --live to replay audio through the actual cumulative interim pipeline.
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let model = PathBuf::from(args.next().ok_or("Supply model.gguf and speech.wav")?);
    let audio = PathBuf::from(args.next().ok_or("Supply speech.wav")?);
    let live = match args.next() {
        None => false,
        Some(arg) if arg == "--live" => true,
        Some(_) => return Err("Usage: dictation_transcribe model.gguf speech.wav [--live]".into()),
    };
    if args.next().is_some() {
        return Err("Usage: dictation_transcribe model.gguf speech.wav [--live]".into());
    }
    if live {
        let began = std::time::Instant::now();
        let mut revisions = 0;
        let text = noli_app_lib::dictation::transcribe_file_live(&model, &audio, |update| {
            revisions += 1;
            println!("interim {:.2}s: {}", began.elapsed().as_secs_f64(), update.text);
        })?;
        println!("final {:.2}s: {text}", began.elapsed().as_secs_f64());
        if revisions == 0 && !text.is_empty() {
            return Err("No interim revision was produced before final inference".into());
        }
    } else {
        let text = noli_app_lib::dictation::transcribe_file(&model, &audio)?;
        println!("{text}");
    }
    Ok(())
}
