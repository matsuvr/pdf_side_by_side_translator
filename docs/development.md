# ネイティブ版のビルドとテスト

開発時に依存パッケージを取得します。実行時のPDF処理・OCR・推論はオフラインです。ビルドは各OSでリポジトリのルートから行います。Python 3.9以降、Git、rustupが必要です。Rustは `rust-toolchain.toml` に固定しています。

## Quintによる形式検証

Node.js 18以降、npm、JDK 21を用意し、リポジトリのルートで実行します。初回はQuintの開発依存とモデル検査器を取得します。macOSではPythonのコマンドには `python3` を使います。

```sh
npm ci --prefix formal
python scripts/verify_quint.py
```

このコマンドは仕様の型検査、シナリオテスト、固定シードによるシミュレーション、TLCでの全到達状態の検査を行います。続いて生成した操作列をRustのC ABIに渡し、Cargoのワークスペーステストを実行します。形式モデルだけを調べる場合は `--models-only` を付けます。検証範囲と反例の読み方は[形式仕様](../formal/README.md)を参照してください。

`--summary` を付けると、QuintとCargoテストの成功ログを省略します。失敗したコマンドの出力はその場で表示するので、反例やテスト名を得るために再実行する必要はありません。

キャッシュだけを変更した場合は `python scripts/verify_quint.py --summary --spec caches` と、変更したキャッシュ動作のRustテストを実行します。複数の仕様に影響する場合は `--spec caches reader` のように並べます。`--spec` 指定時はワークスペース全体のCargoテストを省きます。`navigation` を選ぶとC ABIでの再生も行い、`decode` を選んで実モデルを設定すると生成上限も照合します。形式仕様だけを変更した場合は `--models-only` を併用できます。

実モデルで生成上限も照合する場合は、下記の `OPT_GGUF_TEST_MODEL` を設定してから一括検証を実行します。入力PDF・OCRの応答を制御するセッションテストはモデルなしでも実行できます。

## Windows x64

Visual StudioのMSVC x64ビルドツール、Windows SDK、CMake 3.24以降を使用します。Cargoはロックファイルで指定したGPUIを取得し、Windows SDKの `fxc.exe` でシェーダーをビルドします。初回ビルドではOCRのソースと認識データを固定リビジョンから取得します。

```powershell
python scripts/build.py --model-file G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf
.\build\native\windows-x64\offline-pdf-translator.exe
```

`--model-file` は開発時に検証済みモデルを配置するための引数です。省略するとアプリのみをビルドします。Windows版はPFN公式のQ4_K_M GGUFを使用します。

```powershell
$env:PDF_READER_TEST_MODEL = (Resolve-Path build/native/windows-x64/*.gguf).Path
$env:OPT_GGUF_TEST_MODEL = $env:PDF_READER_TEST_MODEL
cargo test --locked --release --workspace -- --include-ignored
```

画面の動作確認には `tests/fixtures/P01-simple.pdf` を使います。第1・第2ページの訳文を表示し、ページ移動、拡大、検索、原文と訳文の選択・コピーを試します。訳文を選んで入力・貼り付け・削除を行い、内容が変わらないことも確認します。`P15-scanned-text.pdf` ではOCRで読み取った本文が翻訳されることを確認します。

### 自動ベンチマークと Tracy

Windows のデスクトップにサインインして実行します。起動、PDFの第1ページ表示、連続スクロール、訳文の先頭表示を計測します。`--scenario text` ではOCRと翻訳の初回・再利用時を計測します。試行ごとにビューアーを起動し、中央値とp95を端末に表示します。

```powershell
cargo build --locked --release -p pdf-windows-viewer --features bench-support
Copy-Item build/native/reader-ocr/bin/pdf_ocr.dll target/release/
$model = 'G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf'
python scripts/benchmark_windows.py run --viewer target/release/offline-pdf-translator.exe --model $model
```

動作確認だけなら `--samples 1 --warmup 0` を指定します。別のビルドと比較する場合は `--baseline-viewer`、テキスト計測でスレッド数を比較する場合は `--baseline-threads` で基準側を指定します。計測中の表示条件は揃え、ビューアーを操作しないでください。

処理の内訳は `tracy` 機能を付けたビルドを起動し、Tracyからローカルのビューアーに接続して確認できます。

## macOS / Apple Silicon

Mac版では `scripts/build.py` が `scripts/prepare_llama.py` で指定したコミットのllama.cppをビルドし、Rustのビューアーに静的リンクします。ビルドにはXcode、Metal Toolchain、CMakeを使います。推論にはApple SiliconのMetal GPUが必要です。アプリはPFN公式の0.8B Q4_K_M GGUFを読み取り専用で開き、SHA-256を照合した重みを使います。モデルのファイル名とSHA-256は[モデル一覧](../deps/models.json)に記載しています。

```sh
python3 scripts/build.py --model-file "$HOME/Models/plamo-3-translate-0.8b-Q4_K_M.gguf"
open "build/native/macos-arm64/Offline PDF Translator.app"
export MACOSX_DEPLOYMENT_TARGET=14.0
export TOOLCHAINS=Metal
export PDF_READER_TEST_MODEL="$PWD/build/native/macos-arm64/plamo-3-translate-0.8b-Q4_K_M.gguf"
cargo test --locked --release -p pdf-reader -p pdf-windows-viewer -- --include-ignored
```

GPUIの画面はWindowsとMacで共通です。Macでは次のコマンドでFinderからPDFを開く操作を確認できます。

```sh
open -a "$PWD/build/native/macos-arm64/Offline PDF Translator.app" "$PWD/tests/fixtures/P01-simple.pdf"
```

右矢印キーで2ページ目へ進むと、実験に使う12個のサンプルの訳が表示されます。訳文をクリックし、⌘Aで選択、⌘Cでコピーできます。スキャンPDFは⌘Oで `tests/fixtures/P15-scanned-text.pdf` を開き、OCRで読み取った本文の訳を確認します。

モデル不要の回帰テストには `cargo test --locked --release -p pdf-reader` を使います。ビルド、fixture生成、署名、ZIP作成はすべて開発マシンで行います。

Mac版の公開・差し替え前には、公開予定のZIPを新しいフォルダーに展開し、そこにあるアプリをFinderから起動します。ダウンロード時の隔離属性を保ち、App Translocationで起動したことを実行中のプロセスのパスで確認します。「PDFを開く」でmacOS標準の選択画面からPDFを選び、同梱GGUFの手動指定なしで現在のページと次のページに日本語訳が表示されることを確認します。公開後はZIPを再取得し、確認済みのZIPとSHA-256を照合します。
