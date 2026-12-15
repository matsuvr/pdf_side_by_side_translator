# Offline PDF Translator

PDFを左に、そのページの日本語訳を右に表示するオフラインの閲覧専用アプリです。PDFを開くと、同梱のPLaMo 3 Translate 0.8Bが自動で翻訳します。次のページへ進むと訳も切り替わります。

Built with PLaMo

## 使い方

Windows版の配布形式はZIPとインストーラーです。MSIXが同梱されたリリースでは、Windows 10 バージョン1809以降またはWindows 11のx64環境で `offline-pdf-translator-windows-x64.msix` を開きます。旧リリースの `-setup.exe` はそのまま実行します。ZIP版はフォルダーごと展開します。[GitHub Releases](https://github.com/matsuvr/pdf_side_by_side_translator/releases)

1. Windowsのインストーラー版はスタートメニューの「Offline PDF Translator」、ZIP版は `offline-pdf-translator.exe`、Macは `Offline PDF Translator.app` を起動します。
2. 「PDFを開く」で文書を選びます。矢印またはページ番号で移動できます。
3. 原文は初期状態でページ全体を表示します。「−」「＋」、倍率の直接入力、「幅に合わせる」で調整できます。
4. 原文はメニューの「ページの原文をコピー」でコピーできます。右側には生成中の訳文から順に表示され、そのまま選択・コピーできます。「検索」ではPDFの埋め込み本文から一致するページへ移動します。

同じ語句を何度も繰り返すときは、その原文を短く区切って翻訳します。それでも反復する箇所には「〔反復のため、この箇所の訳を省略〕」と表示し、続きを翻訳します。

訳文の書体と日本語のフォント補完はOSの標準に従います。本文を抽出できないページや、抽出時に文字が欠けたページでは、同梱のTesseract OCRで読み取りを試みます。OCRはオフラインで53言語に対応します。翻訳や文字認識ができないときも、元のページを表示します。

## 実行環境とモデル

| | Windows x64 | macOS 14以降・Apple Silicon |
| --- | --- | --- |
| UI | GPUI / Rust | GPUI / Rust |
| 翻訳 | Rust製CPU推論 | llama.cppのMetal推論 |
| 同梱モデル | `plamo-3-translate-0.8b-Q4_K_M.gguf` | `plamo-3-translate-0.8b-Q4_K_M.gguf` |

同梱モデルはWindowsでは実行ファイル、Macではアプリバンドルの隣に配置されます。アプリはモデルを読み取り専用で開きます。PDF・原文・訳文・閲覧位置・キャッシュはセッション中だけ使用します。

公開済みの旧版の操作は、対応するリリースとマニュアルに記載しています。[リリース](https://github.com/matsuvr/pdf_side_by_side_translator/releases) · [公開版のマニュアル](https://matsuvr.github.io/pdf_side_by_side_translator/manual.html)

## おまけの翻訳CLI（Windows x64）

`plamo-translate.exe` は、引数またはUTF-8の標準入力で受け取った原文の言語を自動判定し、日本語訳を標準出力に返します。`plamo-3-translate-0.8b-Q4_K_M.gguf` をexeの隣に置くか、`--model` で既存のGGUFファイルを指定します。オフラインで動作し、設定、履歴、キャッシュのファイルは作りません。

```powershell
.\plamo-translate.exe 'The device has three sensors.'
'Le musée est fermé le lundi.' | .\plamo-translate.exe --model 'G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf'
```

リポジトリのルートで次のコマンドを実行すると、Cランタイムを静的にリンクした `target\release\plamo-translate.exe` ができます。

```powershell
cargo rustc --locked --release -p plamo3-translate-rs --bin plamo-translate -- -C target-feature=+crt-static
```

[ビルドとテスト](docs/development.md) · [Quintによる形式検証](formal/README.md) · [設計](DESIGN.md) · [ライセンス](LICENSE) · [第三者通知](THIRD_PARTY_NOTICES.txt)
