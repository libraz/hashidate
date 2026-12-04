# hashidate

AITuber のためのアバターランタイムです。ブラウザで描いたキャラクターを、ローカルの HTTP API 越しに、1 発話ずつ外から動かします。キャラクターを持つのがレンダラ、台本を持つのが呼び出し側です。

[![CI](https://img.shields.io/github/actions/workflow/status/libraz/hashidate/ci.yml?branch=main&label=CI)](https://github.com/libraz/hashidate/actions)
[![codecov](https://codecov.io/gh/libraz/hashidate/branch/main/graph/badge.svg)](https://codecov.io/gh/libraz/hashidate)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![TypeScript](https://img.shields.io/badge/TypeScript-7-3178C6?logo=typescript&logoColor=white)](https://www.typescriptlang.org/)
[![Node.js](https://img.shields.io/badge/Node.js-%3E%3D22-339933?logo=node.js&logoColor=white)](https://nodejs.org/)
[![three.js](https://img.shields.io/badge/three.js-r187-000000?logo=three.js&logoColor=white)](https://threejs.org/)
[![React](https://img.shields.io/badge/React-19-61DAFB?logo=react&logoColor=white)](https://react.dev/)
[![MCP](https://img.shields.io/badge/MCP-8%20tools-1a6873)](docs/ja/mcp.md)
[![docs](https://img.shields.io/badge/docs-guides-b5892e)](docs/ja/introduction.md)

![台本を流している配信パネル](docs/images/panel.webp)

キューに台本を載せた配信パネルです。1 行が本番、19 行が待機で、どれにも演目が付いています。パネルが叩いているのは、オーケストレータが使うのと同じ制御 API です。

## どのモデルにも依存しません

hashidate はアプリケーションではなくアダプタです。依存関係に提供元の SDK は入っておらず、設定する API キーもありません。人格もプロンプトも台本も会話の状態も持たず、どれも線のこちら側、呼び出し側のものです。線を越えて届くのは発話 1 つ、つまり台詞と、それを何で言うか（プリセット）と、どのショットで言うか（ステージ）だけです。それを受け取ってキャラクターが喋り、演じます。

![境界を越えるもの](docs/images/boundary-ja.svg)

モデルも提供元もフレームワークも差し替えられ、線の右側は何も変わりません。同じランタイムを、任意の言語で書いた LLM のループからも、MCP クライアントからも、モデルを一切使わないシェルスクリプトからも、配信パネルの前にいるオペレータからも動かせますし、1 回の配信の中で混ぜて使えます。

## 使いどころ

| 用途 | 何をするか | 使うインターフェース |
|---|---|---|
| **コメントに答える AITuber** | 何を言うかは呼び出し側が決め、hashidate がそれを喋って演じます。 | `POST /api/command`、または MCP の `speak` |
| **ゲーム画面の上での実況** | 背景を透過させてキャプチャの上に重ね、合成は OBS が行います。 | `?transparent=1&place=bottom-right:0.32x0.6` |
| **スライドを使った説明** | 後ろに PDF を出し、ページ送りを行に載せます。スライドはテキストとして読めるので、モデルがその台本を書けます。 | `deck`、`say --slide 2` |
| **台本どおりの進行** | モデルはどこにも要りません。シェルスクリプトでもオーケストレータとして十分です。 | `yarn ctl say …` |
| **一本撮って動画にする** | 台本を読み込み、合成が進んでいるキューを抱えたまま画角を決め、録画を押します。mp4 が `show/recordings/` に落ちます。 | パネルのキュータブと録画タブ |
| **BGM を敷いた配信** | ローカルの show ディレクトリに置いた MP3 か FLAC を、声とは別の音量と libsonare のエフェクトで鳴らします。 | パネルの BGM タブ、または MCP の `bgm` |
| **手で回す配信** | パネルが操作面の全部で、その操作はすべて同じ API を通ります。 | `/panel/` |
| **組んだモデルの確認** | そのアバターに何を頼めるかは、モデル自身のシェイプとメッシュから発見します。 | `yarn ctl vocab` |

![デモ資料の 1 ページと、同じフレームの隅に立つキャラクター](docs/images/slides.webp)

3 つめを実際に出したところです。資料はサーバがディスクから読む PDF で、キャラクターは同じフレームの隅に置かれ、ページ送りは台詞に乗って届きます。ブラウザソース 1 つで済み、OBS は何も合成しません。

8 つとも実際のコマンド付きで：[使いどころ](docs/ja/use-cases.md)。

## 動かすのに必要なもの

クローンして手に入るのはランタイムだけです。必要なもののうち 2 つは、意図的に同梱していません。

| 必要なもの | 補足 |
|---|---|
| Node 22 と Yarn 4 | `mise.toml` で固定してあります。`mise install` で両方入ります。 |
| Rust ツールチェイン | `rustup` を入れてください。バージョンと `wasm32-unknown-unknown` ターゲットは `rust-toolchain.toml` で固定してあり、最初のビルドで入ります。 |
| **アバター** | 必須で、**同梱していません**。アバターごとに `avatars/<id>.json` があり、モデルの `public/models/<id>.glb` と対になります。どちらのディレクトリも git 管理外なので、クローンしただけでは描くものがありません。これまで動かしてきたモデルは市販品でここから再配布できません。いちばん早いのはそのどちらか、マヌカか旅枕ヨカを買うことです。どちらも `packs/` にパックがあり、購入したパッケージを `make import` でそのまま動くアバターにできます（[パックを取り込む](docs/ja/avatars.md#パックを取り込む)）。それ以外のモデルはご自身で用意して `make glb AVATAR=<id>` で変換し、ファイルを書いてください。制御サーバが登録なしで見つけます。 |
| **声** | 起動には要りませんが、配信するなら必要です。`uv` と Python 3.11 が要り、PyTorch だけで数 GB あります。声を複製する元の録音も実在する人物のもので、**同梱していません**。 |
| Blender、OBS | モデルを変換するときと、結果を配信に乗せるときだけ。 |

声の用意は、1〜2 分ぶんの WAV を `tools/tts/reference/clips/`（そのために空で同梱してあります）に置いて、`make voice` を一度走らせるだけです。声が無くても全体は動き、テキストから組み立てた尺で、無音のまま口だけが動きます。この経路はテストと開発のためのもので、配信で使うものではありません。

声を差し替えられるのは、モデルを差し替えられるのと同じ理由によります。代わりのサイドカーは `POST /speak` で `{ "text": string }` を受けて `audio/*` を返し、`GET /health` で真偽値の `ready` を含む JSON に答えます。[音声](docs/ja/speech.md)を参照してください。

詳細と初回の流れ：[はじめかた](docs/ja/getting-started.md)。

## クイックスタート

```sh
mise install
yarn install
make dev
```

ビューアが `127.0.0.1:5173`、制御 API が `127.0.0.1:8765`、音声サイドカーは環境が作ってあれば `tools/tts/.run/speech.sock` のソケットに立ちます。`yarn dev` なら前の 2 つだけで、`yarn shell` ならパネルとステージをネイティブのウィンドウで開き、3 つとも下で動かします。`yarn mascot` なら、キャラクターを透明なウィンドウでデスクトップに出し、接触を報告します（[デスクトップのマスコット](docs/ja/mascot.md)）。

別のターミナルから動かします。

```sh
yarn ctl vocab                                  # このアバターに何を頼めるか
yarn ctl perform happy                          # 表情とモーションをひと組にしたもの
yarn ctl say "こんばんは" --perform hello --wait
yarn ctl say "[hello]こんばんは。[explain]今日はこの話をします。"
yarn ctl bgm list && yarn ctl bgm play opening.mp3
yarn ctl idle on                                # アイドル時の自動モード。呼吸と視線は常に動いている
yarn ctl watch                                  # 発話のイベントを追う
```

## 構成

![hashidate の構成](docs/images/architecture-ja.svg)

プロセスが 3 つとページが 1 つです。呼び出し側が制御サーバにコマンドを投げ、サーバが SSE でレンダラへ流し、レンダラが結果を報告します。OBS はレンダラのページを写します。ビューアと制御 API は `127.0.0.1` に bind します。制御サーバは `Host` や `Origin` がループバックでない要求を拒否するので、操作者自身のブラウザで開いた別のページからも届きません。[構成](docs/ja/architecture.md)を参照してください。

## ドキュメント

まずここから：[はじめに](docs/ja/introduction.md)、[使いどころ](docs/ja/use-cases.md)、[はじめかた](docs/ja/getting-started.md)。

動かす：[制御 API](docs/ja/control-api.md)、[コマンド](docs/ja/commands.md)、[プリセット](docs/ja/performances.md)、[原稿と演出](docs/ja/lines-and-cues.md)、[台本](docs/ja/scripts.md)、[MCP アダプタ](docs/ja/mcp.md)。

絵と音：[音声](docs/ja/speech.md)、[BGM](docs/ja/bgm.md)、[ステージ](docs/ja/stage.md)、[スライド](docs/ja/slides.md)、[モーション](docs/ja/motions.md)、[録画](docs/ja/recording.md)、[操作面](docs/ja/surfaces.md)、[ネイティブシェル](docs/ja/shell.md)、[デスクトップのマスコット](docs/ja/mascot.md)。

その下：[構成](docs/ja/architecture.md)、[アバター](docs/ja/avatars.md)。

## やらないこと

hashidate はキャラクターを描いて動かすもので、AITuber そのものではありません。言語モデルも音声認識も配信の出力も持ちませんし、何を喋るかを決めるオーケストレータはこのリポジトリの外にあります。例外は音声合成だけで、それも `tools/tts/` の範囲に留めてあります。HTTP 越しに呼ぶだけで import はしないサイドカーです。

ループバック限定であることも意図的です。`--host` フラグも CORS ヘッダもトンネルもありません。検証に使っているアバターは再配布が許されておらず、レンダラを外に出すのはコードの変更である前にライセンスの判断になるためです。

モデルのデータもそのループから出ません。ブラウザが `127.0.0.1` から読んで描くだけで、それを複製・送信したり学習に使ったりする箇所はランタイムのどこにもありません。

エンジンはランタイムであってエディタではありません。リギング・ウェイト・衣装の作成は Blender の仕事で、`tools/blender` がその境目です。

## 開発

```sh
yarn typecheck
yarn lint          # biome
yarn test          # vitest
```

テストは GLB を読まず、コード上で合成のアバターを組み立てます。購入した 16 MB のモデルを必要とするテストは、それを買ったマシンでしか走らないためです。

`src/engine` の数値は、実際のアバター 2 体を見ながら決めたものです。その多くには、何を防ぐために存在するのかを書いたコメントが付いています。変更するときはレンダリングを見て判断してください。

## ライセンス

[Apache-2.0](LICENSE)。このリポジトリのコードが対象です。

`public/models/` の中身は含みません。アバターは市販のモデルで、それぞれの作者の定めた条件の下にあります。チェックアウトして手に入るのはランタイムであって、それが動かしてきたキャラクターではありません。

`public/textures/` の床・布・棚のテクスチャと、壁紙の下地の凹凸は ambientCG の CC0 1.0 です（`WoodFloor051`、`Fabric019`、`Fabric036`、`Plaster001`、`Wood095`）。壁紙（`wallpaper-sprig-base.jpg`）、ラグ（`rug-braided-*.jpg`）、窓の外の景色（`view-*.jpg`）は生成した画像です。景色は 1 つの街並みを描き、それを夕暮れ・夜・雨に描き直しているので、どの時間帯でも部屋は同じ場所を向いています。

額装した絵は、Poly Haven の CC0 [Hanging Picture Frame 01](https://polyhaven.com/a/hanging_picture_frame_01) と [02](https://polyhaven.com/a/hanging_picture_frame_02) に生成した絵を入れています。
