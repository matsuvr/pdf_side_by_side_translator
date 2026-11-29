use plamo3_translate_rs::{Engine, Result, recommended_threads};
use std::{
    env,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

const MODEL: &str = "plamo-3-translate-0.8b-Q4_K_M.gguf";
const CONTEXT: usize = 32768;

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    let model = if args.next_if(|arg| arg == "--model").is_some() {
        Some(PathBuf::from(
            args.next()
                .ok_or("--model に GGUF のパスを指定してください。")?,
        ))
    } else {
        None
    };
    if args.next_if(|arg| arg == "-h" || arg == "--help").is_some() {
        writeln!(
            io::stdout().lock(),
            "使い方  plamo-translate [--model GGUF] [--] [TEXT]\n\
             TEXT を省略すると標準入力 (UTF-8) から読み取ります。\n\
             --model を省略すると実行ファイルの隣にある {MODEL} を使います。\n\
             訳文は標準出力に返します。\n\nBuilt with PLaMo"
        )?;
        return Ok(());
    }
    let end_of_options = args.next_if(|arg| arg == "--").is_some();
    let text = match args.next() {
        Some(arg) => {
            let text = arg
                .into_string()
                .map_err(|_| "原文の引数を読み取れません。")?;
            if !end_of_options && text.starts_with('-') {
                return Err("オプションが不明です。使い方は --help を参照してください。".into());
            }
            if args.next().is_some() {
                return Err("原文は一つの引数にまとめるか、標準入力で渡してください。".into());
            }
            text
        }
        None => {
            let mut text = String::new();
            io::stdin().lock().read_to_string(&mut text)?;
            text
        }
    };
    if text.trim().is_empty() {
        return Err("翻訳するテキストを入力してください。".into());
    }

    let model = match model {
        Some(path) => path,
        None => env::current_exe()?.with_file_name(MODEL),
    };
    let engine = Engine::open(&model, recommended_threads(), CONTEXT)
        .map_err(|error| format!("モデルを開けません（{}）。{error}", model.display()))?;
    let translation = engine.translate_page(&text, || false)?;
    writeln!(io::stdout().lock(), "{translation}")?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "plamo-translate: {error}");
            ExitCode::FAILURE
        }
    }
}
