# 配布

WindowsのGitHub Releaseには、ZIP版と署名済みのMSIX版を同じリリースに掲載します。Windowsのデスクトップにログインし、Windows SDKの `MakeAppx.exe` と `SignTool.exe` を用意します。スクリプトは `PATH` とWindows SDKのインストール先から両ツールを探します。[Windows SDKのパッケージ作成ツール](https://learn.microsoft.com/ja-jp/windows/msix/package/create-app-package-with-makeappx-tool)

ビルド環境とインストール先のWindowsが信頼するコード署名証明書を `Cert:\CurrentUser\My` に用意し、その拇印を `--windows-cert` に指定します。MSIXの発行元には証明書のSubjectを使います。既存のMSIXを更新できるように、リリース間で同じ発行元を使い、アプリのバージョンを上げてください。[MSIXの署名証明書](https://learn.microsoft.com/ja-jp/windows/msix/package/create-certificate-package-signing)

```powershell
$thumbprint = 'コード署名証明書の40桁の拇印'
python scripts/package.py --windows-installer --windows-cert $thumbprint --model-file G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf
```

WindowsのZIP版だけを作る場合は `--windows-installer` を省略します。Macでは `python3 scripts/package.py --model-file <モデルへのパス>` を実行します。

コミット済みソースからビルドし、同梱モデルのSHA-256を照合します。Windowsの両形式には、同じビューワーの実行ファイル、`pdf_ocr.dll`、公式GGUFが入ります。MacのZIPにはアプリバンドルと同じ公式GGUFが入ります。

配布物にはモデルの契約書、日本語の使い方、アプリと依存ライブラリのライセンス、ビルド元コミットを含めます。

配布スクリプトはZIPを新しいフォルダーに展開し、元のファイルと照合します。Windowsでは `PATH` をシステムディレクトリに絞った状態で、展開先のEXEの起動と正常終了を確認します。その後、`offline-pdf-translator-windows-x64.msix` を作成して署名を検証し、ZIPとMSIXを `dist/windows-x64-release/<コミット>/` に出力します。

MSIX版はWindows 10 バージョン1809以降またはWindows 11のx64環境を対象とします。公開前に `.msix` をアプリ インストーラーで開いてインストールし、スタートメニューからの起動、同梱モデルの認識、Windowsの設定からのアンインストールを確認します。[MSIXの対応プラットフォーム](https://learn.microsoft.com/ja-jp/windows/msix/supported-platforms)

Macの既定ビルドはアドホック署名です。配布用の署名・公証には `--windows-cert`、`--mac-identity`、`--notary-profile` が使用できます。詳細は `scripts/package.py --help` を参照してください。
