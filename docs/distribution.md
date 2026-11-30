# 配布

WindowsのGitHub Releaseには、ZIP版とNSISインストーラー版を同じリリースに掲載します。Windowsのデスクトップにログインし、NSIS 3を用意して実行します。既定と異なる場所にNSISを入れている場合は、`makensis.exe` のあるフォルダーを `PATH` に追加してください。

```powershell
python scripts/package.py --windows-installer --model-file G:\Models\plamo-3-translate-0.8b-Q4_K_M.gguf
```

WindowsのZIP版だけを作る場合は `--windows-installer` を省略します。Macでは `python3 scripts/package.py --model-file <モデルへのパス>` を実行します。

コミット済みソースからビルドし、同梱モデルのSHA-256を照合します。Windowsの両形式には、同じビューワーの実行ファイル、`pdf_ocr.dll`、公式GGUFが入ります。MacのZIPにはアプリバンドルとMetal用モデルが入ります。

配布物にはモデルの契約書、日本語の使い方、アプリと依存ライブラリのライセンス、ビルド元コミットを含めます。

配布スクリプトはZIPを新しいフォルダーに展開し、元のファイルと照合します。Windowsでは `PATH` をシステムディレクトリに絞った状態で、展開先のEXEの起動と正常終了を確認します。その後、NSISインストーラーを作り、両方のファイルを `dist/windows-x64-release/<コミット>/` に出力します。

インストーラーは現在のユーザーの `%LOCALAPPDATA%\Programs\Offline PDF Translator` にアプリを配置します。管理者権限は不要です。起動にはスタートメニューを、アンインストールにはWindowsの設定にあるアプリ一覧を使います。公開前にインストール、スタートメニューからの起動、アンインストールを確認します。

Macの既定ビルドはアドホック署名です。配布用の署名・公証には `--windows-cert`、`--mac-identity`、`--notary-profile` が使用できます。詳細は `scripts/package.py --help` を参照してください。
