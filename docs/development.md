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

### 自動ベンチマークと Tracy

Windows のデスクトップにサインインした状態で実行します。ベンチマークは計測用の100ページ PDF を `build/benchmarks` に生成し、試行ごとにビューアーを起動し直します。同じ GGUF とディスプレイ設定を使い、計測中はビューアーを操作しません。

| シナリオ | 計測区間 |
|---|---|
| 最初の画面表示 | プロセス作成から空のビューアーを最初に Present するまで |
| PDF の第1ページ表示 | 文書を開く操作から第1ページの画像を含むフレームの Present まで |
| 連続スクロール | 200% に拡大したページを、毎秒60回を目標に上下へ計120回スクロール。GPUI の描画時間、Present の処理時間と間隔、操作全体の所要時間を記録 |
| 訳文の先頭表示 | 自動翻訳をオンにしてから、空白以外の訳文を含むフレームの Present まで。モデルの初回読み込みも含む |

Present の時刻は GPUI が Windows の描画バックエンドへのフレーム送信を終えた時点です。スクロール中の描画時間は GPUI の CPU 側の処理を測ります。標準設定ではウォームアップを2回、計測を20回行います。各試行でモデルとアプリ内キャッシュは初期状態に戻り、OS のファイルキャッシュは通常どおり使われます。

```powershell
cargo build --locked --release -p pdf-windows-viewer --features bench-support
Copy-Item build/native/reader-ocr/bin/pdf_ocr.dll target/release/
$model = 'G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf'
python scripts/benchmark_windows.py run --viewer target/release/offline-pdf-translator.exe --model $model --output build/benchmarks/before.json
```

変更後も同じ手順でビルドし、出力先を `after.json` にして計測します。動作確認だけなら `--samples 1 --warmup 0` を指定します。比較コマンドは PDF と GGUF の SHA-256、画面サイズ、DPI 倍率、試行数などを照合し、中央値と p95 の変化率を表示します。p95 は値を小さい順に並べ、95% に達する順位の値です。スクロールのフレーム指標は全試行のフレームをまとめて集計します。

```powershell
python scripts/benchmark_windows.py compare build/benchmarks/before.json build/benchmarks/after.json
```

処理の内訳を調べるには、Tracy 0.14.0 の Windows 版 ZIP を展開し、同じシナリオを `tracy` 機能付きビルドで採取します。ビューアーはローカルの `127.0.0.1:8086` で接続を待ち、採取ツールは指定したパスにトレースを書き出します。 [Tracy 0.14.0 公式リリース](https://github.com/wolfpld/tracy/releases/tag/v0.14.0)

```powershell
cargo build --locked --release -p pdf-windows-viewer --features bench-support,tracy
python scripts/benchmark_windows.py profile --viewer target/release/offline-pdf-translator.exe --model $model --capture build/tracy-0.14.0/tracy-capture.exe --output build/benchmarks/viewer.tracy
```

採取は接続後20秒で終了します。採取中にシナリオが終わらない場合は、`--seconds` で採取時間を延ばします。`viewer.tracy` を `tracy-profiler.exe` で開くと、GPUI の描画とフレーム送信、PDF の読み込みとラスタライズ、GGUF の読み込み、PLaMo の prefill・decode、訳文の表示をタイムラインで確認できます。通常の操作をプロファイルする場合は、`tracy` 機能を付けて起動し、Tracy の画面からローカルのビューアーに接続します。採取を止めてからビューアーを閉じます。

#### OCR と翻訳の計測

`run` と `profile` に `--scenario text` を付けます。OCR は `P15-scanned-text.pdf` の同じページを使い、開いたときの自動読み取り、OCR をオンにしたときの自動判定、英語を指定したときの読み取りを測ります。最初の項目はフッターに結果が出るまで、後の2項目は読み取った本文が表示されるまでです。

翻訳では、テキスト PDF の短い第1ページでモデルの初回読み込みを含む時間を測ります。続いて、モデルを読み込んだ状態で、未翻訳の第2ページに移ります。どちらも最初の文字と訳文の完成を計測します。結果には、試行間で同じ文字列が得られたかを照合するための値を記録します。

```powershell
python scripts/benchmark_windows.py run --scenario text --viewer target/release/offline-pdf-translator.exe --model $model --output build/benchmarks/text-before.json
```

推論のスレッド数を比較するときは `OPT_INFERENCE_THREADS` を指定して計測し、`compare --vary-inference-threads` で比較します。スレッド数の設定以外の条件と、認識結果・訳文の照合値は引き続き確認します。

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
