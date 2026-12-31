<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./pi-symbol-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="./pi-symbol-light.svg" />
    <img alt="Open Dash" src="./pi-symbol-light.svg" width="120" />
  </picture>
</p>

<p align="center"><b>Open Dash -- AIエージェントオーケストレーションプラットフォーム</b></p>

<p align="center">
    <a href="https://pidash.airepublic.com"><b>Live</b></a> •
    <a href="https://airepublic.com/"><b>Website</b></a> •
    <a href="https://airepublic.com/docs"><b>Documentation</b></a> •
    <a href="https://airepublic.com/"><b>Community</b></a> •
    <a href="https://x.com/ai_republic"><b>X</b></a>
</p>

<p align="center">
    <a href="./README.md"><b>English</b></a> •
    <a href="./README.zh-CN.md"><b>简体中文</b></a> •
    <b>日本語</b> •
    <a href="./README.pt-BR.md"><b>Português (BR)</b></a> •
    <a href="./README.es.md"><b>Español</b></a> •
    <a href="./README.ko.md"><b>한국어</b></a>
</p>

Open Dash は、**As Coding（非同期バイブコーディング）** のために構築されたオープンソースの AI エージェントオーケストレーションプラットフォームです。これは、何を構築すべきかを定義すれば、コーディングエージェントがバックグラウンドで実装を処理してくれるワークフローです。エージェントの実行を見守ったり、スクロールするターミナルを眺めたりする代わりに、Open Dash を使えば本当に重要な作業、すなわちタスクのスコープ設定、結果のレビュー、プロダクトの出荷に集中できます。

**[pidash.airepublic.com](https://pidash.airepublic.com)** で今すぐお試しください。インストールは不要です。

> Open Dash は日々進化しています。皆さまからの提案、アイデア、バグ報告は私たちにとって大きな助けとなります。
> お気軽に [GitHub ディスカッション](https://github.com/The-AI-Republic/pi-dash/discussions)を開いたり、[Issue を起票](https://github.com/The-AI-Republic/pi-dash/issues)したりしてください。私たちはすべてに目を通し、ほとんどに返信しています。

## 🌟 アーキテクチャ

Open Dash は 3 つの主要コンポーネントで構成されています。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./images/opendash_diagram_white.png" />
    <source media="(prefers-color-scheme: light)" srcset="./images/opendash_diagram_black.png" />
    <img alt="Open Dash architecture diagram" src="./images/opendash_diagram_black.png" width="358" />
  </picture>
</p>

### Open Dash Platform

プロジェクトを管理し、タスクを定義し、エージェントの進捗を監視するための Web ベースのオーケストレーションハブです。作業項目を作成し、サイクルやモジュールに整理し、エージェントの出力をレビューし、分析を追跡する。これらすべてを単一のダッシュボードから行えます。ここが、ターミナルを眺める代わりに時間を費やす場所です。

### Open Dash CLI & Runner Daemon

開発マシン上で動作するローカルのコマンドラインツールとバックグラウンドデーモンです。CLI は Open Dash プラットフォームに接続し、割り当てられたタスクを受け取り、設定された AI エージェントにディスパッチし、結果を報告します。runner デーモンはこのループを継続的に回し続けるため、各タスクを手動でトリガーする必要はありません。

### AI Agent（ユーザー提供）

Open Dash はエージェント非依存であり、お好みのコーディングエージェントを持ち込めます。現在、runner は **Claude Code** と **Codex** をファーストクラスでサポートしています。ディスパッチ層は、オーケストレーションモデルを変更することなく追加のエージェントを組み込めるように設計されています。runner が呼び出すエージェントを設定すれば、残りは Open Dash が処理します。

## 🚀 インストール

> **Open Dash Cloud** が
> **[pidash.airepublic.com](https://pidash.airepublic.com)** で公開されました。サインアップすれば、自身のインフラを運用することなく始められます。セルフホストをご希望ですか？以下の手順に従ってください。

### 1. Open Dash Platform（セルフホスト）

プラットフォームは、Rust API（`rust-api/`。バックグラウンド worker とデータベースマイグレーターも実行します）、React Web アプリ（`apps/web_new/`。インスタンス管理と公開スペースも提供します）、リアルタイムサーバー（`apps/live/`）で構成され、その前段に Caddy プロキシがあります。バックグラウンドジョブは Postgres にキューイングされるため、メッセージブローカーは不要です。Django バックエンドと旧フロントエンドは凍結されており、どのインストール方法にも含まれません。

#### 要件

- Docker Engine（Compose v2 付き）がインストールされ、起動していること
- Node.js バージョン 22 以上（[LTS バージョン](https://nodejs.org/en/about/previous-releases)）（`setup.sh` がワークスペースのパッケージをインストールします）
- Postgres v15 以上、Valkey v7 以上（または Redis 7 以上）、MinIO は Compose ファイルが起動するため、別途インストールは不要です
- **メモリ**: 最低 **12 GB RAM** を推奨
  > RAM が 8 GB しかないシステムでプロジェクトを実行すると、セットアップの失敗やメモリクラッシュが発生する可能性があります（特に Docker コンテナのビルド／起動時や依存関係のインストール時）。可能であれば GitHub Codespaces などのクラウド環境を使用するか、ローカルの RAM を増設してください。

#### セットアップ

1. リポジトリをクローンする

```bash
git clone https://github.com/The-AI-Republic/pi-dash.git [folder-name]
cd [folder-name]
chmod +x setup.sh
```

2. setup.sh を実行する

```bash
./setup.sh
```

`setup.sh` はそれぞれの `.env.example` から `.env`（Postgres、Valkey、MinIO、プロキシのポート）、`rust-api/.env`（Rust API、worker、マイグレーター、live）、`apps/live/.env` を作成します。既存のファイルは上書きしません。`SECRET_KEY`、`LIVE_SERVER_SECRET_KEY`、`ASSISTANT_ENCRYPTION_KEY` は一度だけ生成され、再実行しても変わりません。続いて Rust イメージをビルドし、データベースマイグレーター（`pidash-api migrate up`）を実行します。マイグレーションに失敗すると setup は停止し、何も起動しません。最後に `pnpm install` を実行します。デフォルト設定はポート 80 でのローカルインストール向けです。別のポートを使う場合は、`.env` の `LISTEN_HTTP_PORT` を設定し、`rust-api/.env` の `WEB_URL` と `CORS_ALLOWED_ORIGINS` に同じオリジン（例: `http://localhost:8080`）を設定してください。

3. スタックを起動する

```bash
docker compose up -d
```

`web_new`、Rust の `api` と `worker`、`live`、`proxy`、Postgres、Valkey、MinIO をビルドして起動します。`api` と `worker` はマイグレーターの完了後にのみ起動します。新しいコードを取り込んだ後のアップグレードは `docker compose run --rm migrator && docker compose up -d --build` を実行してください。

4. ブラウザで http://localhost/god-mode/ を開き、インスタンス管理者として自分を登録する
5. ブラウザで http://localhost を開き、同じ認証情報でログインする

ホットリロード付きの開発環境（`docker-compose-local.yml`: Rust API はポート 8000、`web_new` 開発サーバーはポート 3010）については [ローカルでのはじめ方](./docs/wiki/04-getting-started.md) を参照してください。

#### 本番デプロイ

実際のセルフホストデプロイ（ローカル開発ではない場合）では、どこまで自分で管理したいかに応じて方法を選んでください。

- **[All-in-One Docker イメージ](./deployments/aio/community/README.md)** — すべての Open Dash サービスを 1 つのコンテナにまとめ、内部で `supervisord` が管理します。最も簡単な方法: 同じフォルダーの compose バンドル（専用の Postgres、Valkey、MinIO 付き）を使うか、1 つの `docker run` コマンドで自前の Postgres、Valkey、S3 互換ストレージに接続します。デモ、ホームラボ、評価、小規模チームに最適です。
- **[Docker Compose / Swarm によるセルフホスト](./deployments/cli/community/README.md)** — フルのマイクロサービス構成（`web_new`、Rust API・worker・マイグレーター、`live`、Caddy プロキシ、およびデータベース・キャッシュ・ストレージ）。設定項目は増えますが、サービスごとに独立したスケーリングとローリングアップデートが可能です。評価以外の用途ではこちらを推奨します。
- **Kubernetes / Helm** — Helm chart の公開は計画中ですが、まだリリースされていません。[`deployments/kubernetes/community/README.md`](./deployments/kubernetes/community/README.md) を参照してください。

### 2. Open Dash CLI & Runner Daemon

エージェントにタスクを受け取らせて実行させたい任意のマシンに CLI をインストールします。現在サポートされているプラットフォーム:

- **macOS** — Apple Silicon (arm64)
- **macOS** — Intel (x86_64)
- **Linux** — arm64 および x86_64
- **Windows** — x86_64

macOS および Linux では、開発マシンのターミナルで以下のコマンドを実行します:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/latest/download/pidash-installer.sh | sh
```

Windows では、MSI インストーラーをダウンロードして実行します:

<https://github.com/The-AI-Republic/pi-dash/releases/latest/download/pidash-x86_64-pc-windows-msvc.msi>

特定のバージョンに固定する（またはプレリリースをインストールする）には、`latest` をタグに置き換えてください。例: `.../releases/download/opendash-v0.1.39/pidash-installer.sh`。プレリリースは `/latest/` から除外されているため、上記のワンライナーは常に最新の安定版リリースを提供します。完全な固定手順（ラッパー、素のインストーラー、Windows バリアント）は [`runner/README.md`](./runner/README.md#installing-a-specific-version-pinning--prereleases) に記載されています。

次に、マシンを認証して runner を登録します。標準的なフローは 2 つのコマンドです:

```bash
# 1. ブラウザベースの device-code ログイン（`gh auth login` / `stripe login` のような形式）。
#    CLI トークンを ~/.config/pidash/config.toml に保存します。
pidash login --url https://your-pidash-instance.com

# 2. このホストを runner として登録します。手順 1 のトークンを使用するため、
#    enrollment-token の貼り付けは不要です。最初の runner では OS サービス
#    （Linux では systemd ユーザーユニット、macOS では launchd エージェント、
#    Windows ではユーザーごとのスケジュールされたタスク）をインストールし、
#    デーモンを起動します。
pidash runner add --project <project-id>
```

`pidash login`（`pidash auth login` のエイリアス）は、まだ runner が存在しない場合にインラインで runner の追加を促すため、まっさらな開発用ラップトップを単一のコマンドでオンボーディングできます。後から `pidash runner add --project <other-project-id>` でさらに runner を追加できます。

runner デーモンはバックグラウンドで動作し、割り当てられたタスクをポーリングし、AI エージェントにディスパッチし、結果をプラットフォームに報告します。

便利なコマンド:

| コマンド        | 説明                                                                                                 |
| --------------- | ---------------------------------------------------------------------------------------------------- |
| `pidash status` | サービスとデーモンのステータスを表示する                                                             |
| `pidash tui`    | デーモンを監視するためのインタラクティブなターミナル UI を開く                                       |
| `pidash doctor` | プリフライトチェックを実行する（エージェントのインストール、git の設定、プラットフォームへの到達性） |
| `pidash stop`   | デーモンを停止する                                                                                   |

利用可能なすべてのコマンドについては `pidash --help` を参照してください。

### 3. AI Agent（ユーザー提供）

Open Dash は AI エージェントを同梱していません。お好みのものを持ち込んでください。選択したエージェントの CLI が、Open Dash CLI を実行するマシン上にインストールされ、アクセス可能であることを確認してください。runner は現在、2 種類のエージェントを標準でサポートしています:

- **Claude Code** — [`claude`](https://docs.anthropic.com/en/docs/claude-code) をインストールし、`claude --version` が動作することを確認してください。
- **Codex** — [`codex`](https://github.com/openai/codex) をインストールし、`codex --version` が動作することを確認してください。

`pidash doctor` は、本番稼働前に、設定されたエージェントが `PATH` 上にあること、およびクラウドに到達可能であることを検証します。

### 4. コーディングエージェント向け Open Dash スキル（オプション）

[`skill/`](skill/) は、ポータブルなエージェントスキルをパッケージ化したものです。これにより、Claude Code や Codex が `pidash` CLI を介して、コーディングセッションから直接 Open Dash の Issue を作成、一覧表示、移動、検査できます。

```bash
npx @airepublic/pidash-skill-installer           # Claude Code、Codex、またはその両方にインストールします
```

インストーラーはターゲット（デフォルト: すべて）を尋ねます。スキルは npm パッケージに同梱されているため、クローンは不要です。プロンプトをスキップするには `--all`、`--claude-code`、または `--codex` を渡してください。

Codex ユーザーは、Codex セッション内から組み込みの `$skill-installer` を介してインストールすることもできます。環境変数のオーバーライド（`CLAUDE_HOME` / `CODEX_HOME`）、クローンベースのインストール方法、その他の代替手段については [skill README](skill/README.md) を参照してください。

## ⚙️ 使用技術

[![React Router](https://img.shields.io/badge/-React%20Router-CA4245?logo=react-router&style=for-the-badge&logoColor=white)](https://reactrouter.com/)
[![Rust](https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Node JS](https://img.shields.io/badge/node.js-339933?style=for-the-badge&logo=Node.js&logoColor=white)](https://nodejs.org/en)

## 📝 ドキュメント

機能、セットアップ、使用方法について学ぶには、[Open Dash ドキュメント](https://airepublic.com/docs)をご覧ください。

## ❤️ コミュニティ

[GitHub Discussions](https://github.com/The-AI-Republic/pi-dash/discussions) で会話に参加し、X で [@ai_republic](https://x.com/ai_republic) をフォローするか、最新情報については [airepublic.com](https://airepublic.com/) をご覧ください。私たちはすべてのコミュニティチャネルで[行動規範](./CODE_OF_CONDUCT.md)に従っています。

質問、バグ報告、ディスカッションへの参加、アイデアの共有、機能リクエスト、プロジェクトの紹介など、お気軽にどうぞ。皆さまからのご連絡をお待ちしています！

## 🛡️ セキュリティ

Open Dash にセキュリティ脆弱性を発見した場合は、公開 Issue を作成するのではなく、責任を持って報告してください。詳細は [SECURITY.md](./SECURITY.md) を参照してください。

セキュリティ上の問題を開示するには、[privacy_security@airepublic.com](mailto:privacy_security@airepublic.com) までメールでご連絡ください。

## 🤝 コントリビューション

Open Dash には多くの貢献方法があります:

- [バグ](https://github.com/The-AI-Republic/pi-dash/issues/new)を報告したり、機能リクエストを送信したりする。
- ドキュメントをレビューし、それを改善するためのプルリクエストを送信する。誤字の修正でも新しいコンテンツの追加でも構いません。
- [人気の機能リクエスト](https://github.com/The-AI-Republic/pi-dash/issues)に賛成票を投じて支持を示す。

プルリクエスト送信のプロセスの詳細については、[CONTRIBUTING.md](./CONTRIBUTING.md) をお読みください。

### 皆さまなしには成し得ませんでした。

<a href="https://github.com/The-AI-Republic/pi-dash/graphs/contributors">
  コミュニティのコントリビューターの皆さま
</a>

## 謝辞

Open Dash は、オープンソースのプロジェクト管理ツールである [Plane](https://github.com/makeplane/plane) の上に構築されています。Open Dash を可能にする基盤を築いてくれた Plane チームとそのコントリビューターの皆さまに感謝します。

## ライセンス

本プロジェクトは [GNU Affero General Public License v3.0](./LICENSE.txt) の下でライセンスされています。
