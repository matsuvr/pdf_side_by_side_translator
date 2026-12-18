# Offline PDF Translator

PDFの原文と日本語訳を左右に並べて読める無料の閲覧アプリです。翻訳モデルと文字認識（OCR）を同梱しているので、インストール後はインターネット接続やアカウントが不要です。

## 対応環境

- **Mac**　Apple Silicon 搭載の Mac、macOS 14 以降に対応します。Mac App Store での公開を準備中です。
- **Windows**　Windows 10 バージョン 1809 以降または Windows 11 の x64 版に対応します。`offline-pdf-translator-windows-x64.msix` を開いてインストールします。

翻訳モデル（GGUF）とOCRの言語データ（`tessdata`）は、Windows では MSIX 内の実行ファイルと同じ階層に、Mac ではアプリ内の `Contents/Resources` に同梱しています。初回起動時のダウンロードや展開は不要です。

## PDFを読む

1. 「PDFを開く」で文書を選ぶと、左に原文、右に表示中のページの日本語訳が順に表示されます。
2. 矢印またはページ番号で移動すると、訳文も切り替わります。原文の文字が小さいときは「幅に合わせる」を選びます。
3. 原文と訳文は選択してコピーできます。PDF内の文字を検索するときは、Mac では ⌘F、Windows では Ctrl+F を押します。

スキャンしたページでは、53言語に対応したOCRで文字の読み取りを試みます。文字認識や翻訳には誤りや省略が生じることがあります。重要な内容は原文もご確認ください。

PDFは読み取り専用で開きます。文書を外部に送信せず、アプリを終了すると訳文や閲覧履歴は破棄されます。

[ユーザーガイド](https://matsuvr.github.io/pdf_side_by_side_translator/manual.html) · [プライバシーポリシー](docs/privacy.txt) · [ライセンス](LICENSE) · [第三者通知](THIRD_PARTY_NOTICES.txt)

Built with PLaMo
