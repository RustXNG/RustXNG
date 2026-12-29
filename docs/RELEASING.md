# CI・自動リリース

通常の変更はPRで検証し、`main`の成功した`CI`から`Release Automation`（Release Please）がバージョン・CHANGELOG・インストール例を更新するリリースPRを自動作成します。
リリースPRも`CI Gate`が通過するとMergifyにより自動でsquashマージされ、`main`の`CI`成功後にバイナリ配布・コンテナ公開・crates.io公開まで自動で完了します。
リリースを一時停止したい場合は、どのメンテナーでもリリースPRに`merge:hold`ラベルを付けて止めることができます。日常の運用手順は[メンテナー運用ガイド](MAINTAINING.md)を参照してください。

GitHubの仕様により、標準の`GITHUB_TOKEN`で作成されたPRではワークフローが自動起動せず、メンテナーによる「Approve workflows to run」承認が必要になります。
リポジトリシークレット`RELEASE_PLEASE_TOKEN`（`contents: write`と`pull-requests: write`のみを持つメンテナー所有のFine-grained PAT、または専用GitHub Appトークン）を設定すると、PR作成から`CI`起動・自動マージ・公開まで完全に無人で完了します（専用GitHub Appを使う場合は、`.mergify.yml`のリリースPR条件に`<app-slug>[bot]`も追加します）。未設定または空の場合は`GITHUB_TOKEN`へフォールバックします。失効・取消済みのトークンが残っている場合はHTTP 401で失敗するため、オーナーがローテーションまたは削除してください（下書きリリースの作成は常に`GITHUB_TOKEN`を使い、`github-actions[bot]`作成者の検証を維持します）。

下書きの公開処理中は、次のリリースPRを作りません。下書きの作成と候補PRの作成を分け、現在版の公開リリースとタグが揃っていることをPR作成の前提にします。
公開済みの起点が見つからない場合は停止し、初期化用の古い起点から履歴を再評価しません。

```mermaid
flowchart LR
  A[変更PR] --> B["CI (CI Gate)"]
  B --> C[Release Automation PR]
  C --> D["CI Gate -> Mergify自動マージ"]
  D --> E["main の CI 成功"]
  E --> F[6対象のバイナリ検証]
  E --> H[amd64とarm64のコンテナ検証]
  F --> G[GitHubの下書きへ保存]
  G --> I[正式公開とlatest更新]
  H --> I
  I --> J[crates.io公開]
```

## CIで確認すること

必須チェックは`CI`ワークフロー末尾の集約ジョブ**`CI Gate`**の1件です。PRでは`tools/ci_changes.py`により変更領域に応じて不要な重いジョブをフェイルクローズドに省略し、`main`へのpushと手動実行では全ジョブを実行します。

- `Lint & Docs`: `rustfmt`、Python評価器・整合性・リリース・監査ポリシーテスト、プロバイダー台帳、Markdown lint。
- `Test (ubuntu-latest / macos-latest / windows-latest)`: 3 OSでのRustテスト、Linux Clippy、x86_64 Linux native kernels、導入のオフラインスモークテスト。
- `Slim Build Check`、`MSRV (1.89)`、`Linux ARM64`: `--no-default-features`検査、Rust 1.89最低対応版、ネイティブARM64検証。
- `MySQL Integration`: 使い捨てMariaDBでのMySQL・MariaDBエンジンの実接続、パラメーター束縛、ページング。
- `Docker (amd64)`・`Docker (arm64)`: BuildKitレイヤーキャッシュ付きのネイティブコンテナビルド、起動、バージョン、`/healthz`・`/readyz`確認（`Dockerfile`のキャッシュマウントはローカル再ビルドを高速化）。
- `SDKs (Python & TypeScript)`・`Website Build`・`Workflow & Policy Lint`・`Security Audit`: SDKテスト、サイトビルド、`actionlint`/`.mergify.yml`検証、RustSec/`cargo deny`。

重い実ブラウザー検証（Playwright Firefox）は別ワークフロー`Browser Tests`（`.github/workflows/browser-tests.yml`）へ分離しており、レンダラー関連ファイルの変更時と夜間スケジュールで実行されます。コード品質解析は`Code Quality`（`.github/workflows/code-quality.yml`）でコード変更PR・`main`・週次スケジュール実行されます。

ActionsはコミットSHAで固定し、Dependabotが更新PRを作ります。通常のジョブのトークンは読み取り専用です。
リリースPRのタイトルはConventional Commitsに従ってください。`fix:`、`feat:`、`feat!:`等が次の版と変更履歴に反映されます。
0.xの互換性を壊す変更はMINORを進める設定です。

## 公開前の検証

リリースタグ・`Cargo.toml`・`Cargo.lock`の版が一致し、当該コミットが`main`の履歴にあり、そのコミットのpush `CI`が成功したことを要求します。
PRのCI成功、別コミットの成功、取得できなかったCI情報を代用しません。対象ソースの`Cargo.lock`を最新の勧告でもう一度監査するため、過去にCIが成功した旧版でも新たな脆弱性があれば停止します。`CHANGELOG.md`に対象版の本文がない場合も停止します。

`.github/release-targets.json`の6対象をビルドし、実行ファイルの形式とCPUを確認します。同時に`Container Build`（`phase: build`）が`amd64`と`arm64`のネイティブコンテナを並列ビルド・起動検証して一時的なステージング参照のみをpushします。バージョン付きマニフェスト（`:X.Y.Z`）とコンテナのSBOM・ビルド証明は、全6バイナリの`stage`が成功した後にのみ公開されます。
Linux・Windows・macOS ARM64では版の確認とローカル偽エンジンによる起動テストを実行します。
macOS IntelはARM64 runnerでクロスビルドするため、形式の確認までで、Intel実機での実行を検証したとは扱いません。
Linux GNUの最低glibcはx86_64がUbuntu 22.04相当、ARM64がUbuntu 24.04相当です。

全バイナリ、SHA-256、LICENSE、NOTICEがそろうまで公開しません。実際のアップロード後にもダウンロードしてチェックサムを確認します。
コミットとファイルのハッシュを記載した`release-manifest.json`を付けます。
GitHubのビルド証明（provenance attestation）は、ドライランや公開済みリリースの再実行を含むすべての実行で、条件なしに`dist/*`へ付けます。
証明に記録されるのはワークフローを実行したコミットです。`source_ref`で古いソースを復旧した場合はビルド対象と一致しないため、ビルド対象は`release-manifest.json`で確認します。
コンテナイメージのSBOMとビルド証明は、ドライラン以外の実行で付けます。

コンテナは2つのネイティブrunnerでビルドして起動を確認し、その後にステージング参照をpushします。
両方が成功してからバージョン付きのマニフェストを作成します。GitHubのリリース公開後に、検証したdigestを`latest`とMINORの参照へ反映します。
GitHubとGHCRをまたぐ完全な原子操作ではないため、途中失敗時は下記の再実行で整合させます。公開前の失敗ではGitHubのリリースは下書きに留まります。

## リリース候補（`-rc.N`）

`vMAJOR.MINOR.PATCH-rc.N`（Nは1以上）のタグはプレリリースとして扱います。

- GitHubではPre-releaseとして公開し、Latestにはしません。
- GHCRにはバージョンのタグ（例: `:1.0.0-rc.1`）だけを作ります。`latest`とMINORの参照は変えません。
- crates.ioには、`CARGO_REGISTRY_TOKEN`があればプレリリース版として公開します。

Release PleaseはRCを作らないため、手動で準備します。

1. `Cargo.toml`と`Cargo.lock`の版を`1.0.0-rc.1`にし、`CHANGELOG.md`に`## [1.0.0-rc.1]`の節と本文を追加して、PRで`main`へ入れます。
2. `main`のそのコミットのpush `CI`が成功したことを確認します。
3. 必要なら、タグを作る前にドライランします（`source_ref`にはそのコミットを指定）。

   ```bash
   gh workflow run release.yml -f tag=v1.0.0-rc.1 -f source_ref=<commit> -f dry_run=true
   ```

4. タグをpushすると`Release`が起動し、公開まで進みます。

   ```bash
   git tag v1.0.0-rc.1 <commit>
   git push origin v1.0.0-rc.1
   ```

失敗した場合の再実行は、次のように手動で起動します。

```bash
gh workflow run release.yml -f tag=v1.0.0-rc.1 -f dry_run=false
```

## 再実行とドライラン

Actionsの`Release`（`release.yml`）はどのメンテナーでも手動起動できます。既定は`dry_run = true`で、GitHub ReleaseとGHCRへ公開しません。
未公開のリリースPRを試す場合は、予定タグとそのPRの`source_ref`を指定します。
`dry_run = false`では、手動でも`main`の対象コミットの成功`CI`・版の一致を要求します。

失敗した自動リリースは同じタグとコミットで`Release`を再実行できます。下書きのアセットは再作成できますが、公開済みのバイナリやバージョン付きコンテナ参照は上書きしません。
対象コミットの後に`main`でワークフローファイルが変わっていると、標準トークンはそのコミットを指すリリースやタグを作れず、`HTTP 403: Resource not accessible by integration`で止まります。
その場合はメンテナーが対象コミットにタグを付けてから、`source_ref`にそのコミットを指定して再実行します。
公開済みリリースの再実行は保存済みアセットを検証し、現在のlatest以上の版の場合だけ、同じソースのコンテナ参照を再確認してエイリアスを補修します。古い版を再実行してlatestを巻き戻しません。古い5対象の版では`legacy_assets = true`を指定します。
コンテナのMINOR・latestの更新で失敗した場合も、同じタグとコミットで再実行します。

バージョンタグの更新・削除はルールセットで保護します。標準GitHub Actionsトークンをタグ作成の例外に登録できないため、
作成そのものの制限は置かず、配布処理側で`main`・`CI`・版の一致を検査します。作成済みタグを自動処理で移動させません。

## 定期チェック

- `Security Audit`（`security.yml`）: 毎日、最新のRustSec勧告と`cargo deny`を検査します。
- `Nightly Checks`（`nightly-bench.yml`）: 毎日、保存観測の再集計、台帳、回帰テスト、fuzzハーネスのビルドと短時間実行を行います。
- `Browser Tests`（`browser-tests.yml`）: 毎日、実Firefoxによるレンダリング回帰を3 OSで検証します。
- `Maintenance`（`maintenance.yml`）: 毎日、定期ワークフローの連続失敗や3日以上の停止を検知し、Issueを自動開閉します。

外部検索先に自動で負荷をかける定期ベンチは停止しました。新しいライブ評価は[プロバイダー確認](PROVIDERS.md)を踏まえ、構成と条件を決めて実行します。
