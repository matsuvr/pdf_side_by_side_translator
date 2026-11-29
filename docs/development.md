# ネイティブ版のビルドとテスト

開発時に依存パッケージを取得します。実行時のPDF処理・OCR・推論はオフラインです。ビルドは各OSでリポジトリのルートから行います。Python 3.9以降、Git、rustupが必要です。Rustは `rust-toolchain.toml` に固定しています。

## Quintによる形式検証

Node.js 18以降、npm、JDK 21を用意し、リポジトリのルートで実行します。初回はQuintの開発依存とモデル検査器を取得します。macOSではPythonのコマンドには `python3` を使います。

```sh
npm ci --prefix formal
python scripts/verify_quint.py
```

このコマンドは仕様の型検査、シナリオテスト、固定シードによるシミュレーション、TLCでの全到達状態の検査を行います。続いて生成した操作列をRustのC ABIに渡し、Cargoのワークスペーステストを実行します。形式モデルだけを調べる場合は `--models-only` を付けます。検証範囲と反例の読み方は[形式仕様](../formal/README.md)を参照してください。

Windowsの実モデルで生成上限も照合する場合は、下記の `OPT_GGUF_TEST_MODEL` を設定してから一括検証を実行します。入力PDF・OCRの応答を制御するセッションテストはモデルなしでも実行できます。

## Windows x64

Visual StudioのMSVC x64ビルドツール、Windows SDK、CMake 3.24以降を使用します。Cargoはロックファイルで指定したGPUIを取得し、Windows SDKの `fxc.exe` でシェーダーをビルドします。初回ビルドではOCRのソースと認識データを固定リビジョンから取得します。

```powershell
python scripts/build.py --model-file G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf
.\build\native\windows-x64\offline-pdf-translator.exe
```

`--model-file` は開発時に検証済みモデルを配置するための引数です。省略するとアプリのみをビルドします。Windows版もPFN公式のQ4_K_M GGUFを使用します。

```powershell
$env:PDF_READER_TEST_MODEL = (Resolve-Path build/native/windows-x64/*.gguf).Path
$env:OPT_GGUF_TEST_MODEL = $env:PDF_READER_TEST_MODEL
cargo test --locked --release --workspace -- --include-ignored
```

画面の動作確認には `tests/fixtures/P01-simple.pdf` を使います。第1・第2ページの訳文を表示し、ページ移動、拡大、検索、原文と訳文の選択・コピーを試します。訳文を選んで入力・貼り付け・削除を行い、内容が変わらないことも確認します。`P15-scanned-text.pdf` ではOCRで読み取った本文が翻訳されることを確認します。

## macOS / Apple Silicon

XcodeとMetal Toolchainを使って、専用のMetalシェーダーをmacOS 14向けのMetalライブラリにコンパイルします。モデルの作り方と測定条件は[Metal版の検証記録](../experiments/metal-q4/README.md)を参照してください。

```sh
python3 scripts/build.py --model-file "$HOME/Models/plamo3-translate-0.8b-metal-q4.safetensors"
open "build/native/macos-arm64/Offline PDF Translator.app"
export MACOSX_DEPLOYMENT_TARGET=14.0
export PDF_READER_TEST_MODEL="$PWD/build/native/macos-arm64/plamo3-translate-0.8b-metal-q4.safetensors"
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

モデル不要の回帰テストには `cargo test --locked --release -p pdf-reader` を使います。ビルド、fixture生成、署名、ZIP作成はすべて開発マシンで行います。
