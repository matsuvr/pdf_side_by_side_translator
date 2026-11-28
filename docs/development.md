# ネイティブ版のビルドとテスト

開発時に依存パッケージを取得します。実行時のPDF処理・OCR・推論はオフラインです。ビルドは各OSでリポジトリのルートから行います。Python 3.9以降、Git、rustupが必要です。Rustは `rust-toolchain.toml` に固定しています。

## Quintによる形式検証

Node.js 18以降、npm、JDK 21を用意し、リポジトリのルートで実行します。初回はQuintの開発依存とモデル検査器を取得します。macOSでは下記のllama.cppの準備を先に行い、Pythonのコマンドには `python3` を使います。

```sh
npm ci --prefix formal
python scripts/verify_quint.py
```

このコマンドは仕様の型検査、シナリオテスト、固定シードによるシミュレーション、TLCでの全到達状態の検査を行います。続いて生成した操作列をRustのC ABIに渡し、Cargoのワークスペーステストを実行します。形式モデルだけを調べる場合は `--models-only` を付けます。検証範囲と反例の読み方は[形式仕様](../formal/README.md)を参照してください。

Windowsの実モデルで生成上限も照合する場合は、下記の `OPT_GGUF_TEST_MODEL` を設定してから一括検証を実行します。入力PDF・OCRの応答を制御するセッションテストはモデルなしでも実行できます。

## Windows x64

Visual StudioのMSVC x64ビルドツール、Windows SDK、.NET 11 SDK、CMake 3.24以降を使用します。初回ビルドではOCRのソースと認識データを固定リビジョンから取得します。WinUIと.NETランタイムはビルド時に配布フォルダーへ配置します。

```powershell
python scripts/build.py --model-file G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf
.\build\native\windows-x64\offline-pdf-translator.exe
```

`--model-file` は開発時に検証済みモデルを配置するための引数です。省略するとアプリのみをビルドします。Windows版もPFN公式のQ4_K_M GGUFを使用します。

```powershell
$env:PDF_READER_TEST_MODEL = (Resolve-Path build/native/windows-x64/*.gguf).Path
$env:OPT_GGUF_TEST_MODEL = $env:PDF_READER_TEST_MODEL
cargo test --locked --release --workspace -- --include-ignored
powershell -NoProfile -File tests/native/WindowsViewerTest.ps1 -Exe build/native/windows-x64/offline-pdf-translator.exe
```

## macOS / Apple Silicon

XcodeコマンドラインツールとCMakeが必要です。ビルドスクリプトが固定リビジョンのllama.cppを `.work` に取得し、Metalライブラリを埋め込みます。Rust側のC APIは同じチェックアウトのヘッダーから生成します。

```sh
python3 scripts/build.py --model-file "$HOME/Models/plamo-3-translate-0.8b-Q4_K_M.gguf"
open "build/native/macos-arm64/Offline PDF Translator.app"
export MACOSX_DEPLOYMENT_TARGET=14.0
export PDF_READER_TEST_MODEL="$PWD/build/native/macos-arm64/plamo-3-translate-0.8b-Q4_K_M.gguf"
cargo test --locked --release -p pdf-reader -- --include-ignored
```

SwiftUIのウィンドウから、訳文の表示・選択・標準フォント・ページ移動・終了処理を確認するテストは次のコマンドで実行します。テスト実行ファイルもモデルの隣に置きます。

```sh
out="$PWD/build/native/macos-arm64"
lib="$out/Offline PDF Translator.app/Contents/Frameworks"
swiftc -swift-version 5 -parse-as-library -DVIEWER_UI_TEST -target arm64-apple-macosx14.0 \
  -I crates/reader/include -L "$lib" -lpdf_reader -Xlinker -rpath -Xlinker "$lib" \
  apps/macos/Viewer.swift tests/native/MacViewerTest.swift -o "$out/mac-viewer-test"
"$out/mac-viewer-test" "$PWD/tests/fixtures/P01-simple.pdf"
```

モデル不要の回帰テストには `cargo test --locked --release -p pdf-reader` を使います。Macの初回は先に `python3 scripts/prepare_llama.py` を実行してください。ビルド、fixture生成、署名、ZIP作成はすべて開発マシンで行います。
