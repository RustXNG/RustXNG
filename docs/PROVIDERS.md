# 検索プロバイダーの接続方式と利用条件

RustXNGは外部プロバイダーの検索結果を統合します。RustXNGのAGPLライセンスはコードの利用条件であり、
外部サイトの自動取得、検索結果の保存・再利用・再配布を許可するものではありません。
APIキーの要否、取得方式、認証、クォータ、利用目的、再配布条件はプロバイダーごとに確認してください。
公開APIやRSSであることだけでも、無制限の自動利用を意味しません。

## 2026-11-05のStandard設定と監査

Bing（検索・ニュース・画像・動画）、Seznam、eBay、Pinterest、IMDb、Rotten Tomatoes、
Flickrの非API経路、Unsplashの内部API経路を既定無効にしました。
これらの変更は許諾の確認状況に基づく保守上の判断です。
特にSeznamとRotten Tomatoesは、禁止の断定ではなく適用範囲の確認待ちです。
除外した検索元はStandardとCleanでは既定で有効にしません（オプトインの`full`プロファイルでは、権利リスクの高いAnna's Archive・Kickass・iQiyiやキャッシュ競合のある`braveapi`等を除き同梱Web/HTML検索元を有効化します）。**Fullを選ぶだけで個別の利用許諾が得られるわけではありません。** 禁止・制限された取得方式を利用するには、必要な個別の許可や契約を先に確認してください。利用者の明示的な設定上書きも、提供元の規約を変更しません。

[監査台帳](provider-policy.json)には取得先・方式・一次資料・個別の確認日・条件を記録します。
新たに確認した一次資料は、[eBayの利用規約](https://www.ebay.com/help/policies/member-behavior-policies/user-agreement?id=4259)、
[Pinterestの利用規約](https://policy.pinterest.com/en/terms-of-service)、
[IMDbのデータ利用案内](https://help.imdb.com/article/imdb/general-information/can-i-use-imdb-data-in-my-software/G5JTRESSHJBBHTGX)、
[Flickrの利用規約](https://www.flickr.com/help/terms)、
[Rotten Tomatoesの規約案内](https://www.rottentomatoes.com/policies/terms-and-policies)、
[Unsplashの公式API文書](https://unsplash.com/documentation)です。
[従来のBing Search APIは2025-08-11に終了](https://learn.microsoft.com/en-us/lifecycle/announcements/bing-search-api-retirement)しており、
そのAPIへの単純な置き換えは行いません。

[Nominatimの公開サーバー方針](https://operations.osmfoundation.org/policies/nominatim/)と
[MwmblのAPI規約](https://developer.mwmbl.org/terms/)に合わせ、該当ホストだけ送信間隔を1,100msに設定しました。
キャッシュヒットは送信枠を消費せず、同一リクエストの同時キャッシュミスは1回にまとめます。
他ホストの既定間隔は0msのままで、並列検索を維持します。
間隔制御と同時リクエストの集約はプロセス内の機能です。
複数プロセス・複数台で運用する場合は全体の送信量を別途調整してください。

Nominatimではハードコードした古いUAを削除し、現行バージョンと`[outgoing] contact`を使います。
結果の本文とメタデータにOpenStreetMapの帰属を含めます。
公開サーバーは少量の利用者による検索向けです。自動補完・体系的取得・汎用の再販売に使えません。
運用者自身による用途の判断と方針への対応が必要です。
`[[engines]] name = "openstreetmap"` の `base_url` に検索エンドポイント全体を指定すれば、
自前または契約済みのサービスへ切り替えられます。

Mwmblの匿名枠は月1,000回・毎秒1回です。月間枠は上流で適用され、RustXNGは残量を推定しません。
APIへのアクセス条件と返却データのCC BY-NC-SA 4.0は別です。
商用アプリからAPIに接続できても、結果の商用再利用まで許可されたとは扱えません。
保存・再配布時は帰属、非営利条件、継承条件、原著作物の権利を確認してください。
公開APIの結果には`source_license`・`source_license_url`・`source_terms_url`を付けます。
自前のMwmblエンドポイントには、この公開サービスのライセンスを自動適用しません。

Hacker NewsとEurope PMCも台帳に記録しました。
[HN Algoliaの実装とAPI案内](https://github.com/algolia/hn-search)は検索経路の資料であり、
投稿内容の無制限な再利用許諾ではありません。
[EMBL-EBIの規約](https://www.ebi.ac.uk/about/terms-of-use/)は2026-10-14改訂版を確認し、
第三者の抄録・本文の権利は別に残ることを記録しています。

権利面のリスクが高い検索元（Anna's Archive、Kickass、iQiyi）は、確認の結果がどうであれ既定無効のままにします。
Anna's Archiveはシャドウライブラリのミラー検索で、ミラー資料の配布可否は規約の確認だけでは解決しません。
Kickassはトレント索引であり、規約に加えて権利上のリスクが別に残ります（[台帳](provider-policy.json)では未確認として記録）。
iQiyiは[利用規約](https://www.iqiyi.com/kszt/iQIYI_Partner_Services_Terms_of_Use.html)が事前の明示的な書面同意なしの取得を禁止しています。
この3件について、有効化を前提とした個別許諾の確認は行いません。

CIの`python tools/check_provider_policy.py`はStandard・Clean・Fullを検査します。Cleanは検索時に外部プロバイダーを呼ばないローカル索引専用構成です。StandardとCleanでは確認記録を持つ検索元のみを許可します。Fullは利用者が明示的に選ぶオプトイン構成であり、確認済みエントリの整合性（ソースハッシュ・期限・キーゲート・最低間隔）と同梱アダプターの存在・記録済み最低間隔を検証した上で、`standard`で無効なWeb/HTMLスクレイパーや任意のBYOK/API検索元を有効化できます。
**有効45件（外部43件・ローカル検索元2件）すべてに、対象の取得先と用途を限定した確認記録があります。** 未確認・制限対象は既定無効です。
一般的なMediaWiki/JSONアダプターの確認を別サイトに流用できません。設定の取得先、最低間隔、
アダプターのソースハッシュを照合し、変更時は一次資料と実装の再確認を必要とします。
[確認待ち一覧](provider-review-pending.json)は無効な検索元の作業一覧で、例外許可ではありません。

Standardも識別できるUser-Agentを既定で使います。`identified_ua`（既定`true`）では全上流リクエストが `rustxng/<版> (+https://github.com/RustXNG/RustXNG[; 連絡先])` を送り、かつてのブラウザ風ローテーション用UAプールはコードから削除しました。`identified_ua = false` は設定として引き続き受け付けますが、その場合もブラウザを装わない `rustxng/<版>` だけを送ります（ただし文書化されたAPIホスト向けには、各提供元の識別要件に従い連絡先付きの識別UAを維持します）。この互換設定は、ブロックやアクセス制限の回避に使ってはいけません。
`[outgoing] contact`（メールアドレスまたはURL）を設定すると、識別UAの末尾に運用者への連絡先が付きます。Nominatimなど、クライアントの連絡先を求める公開APIの運用方針に合わせるための設定です。RustXNGはUA偽装・CAPTCHA突破・プロキシ切替で拒否を回避しません。
追加したホスト別の間隔は、
crates.io・Repology・Packagist・Wibyが1,100ms、arXiv・Openverseが3,100msです。PubMedは独自の二段階通信が共有制御を通らないため、既定無効にしました。
固定間隔はIP・アカウント単位の日次/月次枠の代わりにはなりません。429/Retry-Afterと休止も既存の共有経路で扱います。

旧`--profile api`は廃止されました。Exaの有料APIは現在、`--profile full`で追加される検索元の一つです。`EXA_API_KEY`または明示設定したキーがなければ起動時にスキップされます。`lite`検索、10件、500文字のhighlightsを使い、期間指定は`startPublishedDate`へ変換します。**FullはStandardに加えて、`standard`で無効な同梱Web/HTMLスクレイパーおよび任意のBYOK/API検索元を有効化するオプトイン構成です（キー必須APIは未設定時に起動時スキップ。ローカルDB・個別URL必須エンジン・`braveapi`は既定無効）。** Exaだけを使いたい場合は、別途利用条件を確認した上で個別の設定を使用してください。料金・アカウントの枠と第三者コンテンツの権利は別です。
Open-Meteoの無料経路は非商用限定、Mwmblの返却データはCC BY-NC-SAなど、条件付きの検索元も含みます。
商用利用・保存・再配布を一括で許可された構成とは説明しません。

速度と検索品質の検証は[変更前後の測定記録](PERFORMANCE-2026-11-05.md)に分けて記載します。
2026-11-04以前の結果は当時の構成の履歴であり、新しいStandardの実測値ではありません。

## 2026-11-03の既定設定の変更

| エンジン | 実装の取得方式 | 一次資料で確認した制約 | 判断 |
| --- | --- | --- | --- |
| Yahoo! JAPAN | `search.yahoo.co.jp/search` のHTML解析 | [公式ヘルプ](https://support.yahoo-net.jp/PccSearch/s/article/H000015794)は、インデックス作成目的のクロール等の例外を除き、スクレイピング等の機械的な情報収集・利用を禁止 | 許諾未確認のため既定無効 |
| Mojeek | `www.mojeek.com/search` のHTML解析 | [Terms §3(5)](https://www.mojeek.com/about/terms.html)は認可API利用者を除く自動アクセスと、事前同意のないスクレイピングを禁止 | 許諾未確認のため既定無効 |
| Bing | `www.bing.com/search` のHTML解析 | [Microsoftサービス規約「BingおよびMSN」](https://www.microsoft.com/ja-jp/servicesagreement)には利用・再配布・独自製品での利用の制約がある | 2026-11-05に既定無効へ変更 |

これは個別利用の違法性の判断ではありません。許諾を確認できていないHTML経路を標準利用から外す保守上の判断です。
Yahoo! JAPANとMojeekのアダプターは残します。利用者が明示的に有効化する場合は、先に必要な許可・契約を確認してください。
既存のユーザー設定が `disabled = false` を明示していれば、その指定は引き続き優先されます。
既存の有効化設定も見直してください。プロキシ・UA変更やCAPTCHA回避を、利用条件の問題の解決策として扱いません。

## 2026-11-03の追加変更（監査 `RustXNG_全270プロバイダー規約・性能監査` への対応）

| 変更 | 内容 |
| --- | --- |
| NAVER・Keenable・Swisscows を既定無効 | NAVER は公表規約との整合が未確認。Keenable は API キーがなくても公開エンドポイントを呼ぶ。Swisscows は署名付きエンドポイントの第三者利用が未確認。有効化する場合は先に許可・条件を確認してください |
| API 提供元には識別できる User-Agent を送る | Wikimedia 系、GitHub、crates.io、PyPI、npm、Crossref、OpenAlex、Semantic Scholar、StackExchange、arXiv、Openverse、OSM（Nominatim・Photon）、Open-Meteo 宛ての通信は、ブラウザ風のローテーションではなく `rustxng/<版> (+https://github.com/RustXNG/RustXNG[; 連絡先])` を使う。連絡先は `[outgoing] contact` |
| `read_page` / 生本文取得 | 識別できる User-Agent を使い、robots.txt（RFC 9309）に従う。robots.txt に到達できない場合のみ、利用者が求めたページは取得を続ける |
| カテゴリ指定の誤り 22 件を修正 | `categories = ["g","e","n",...]` のように 1 文字ずつの配列になっていた。20 件は設定上有効だったが、実際にはどのカテゴリにも属していなかった。**修正後も、これまで一度も動いていないことを踏まえて 20 件とも既定無効にした**（有効化は各プロバイダーの確認後） |
| 比較表現の修正 | `settings.toml` のコメントから他社サービスとの優劣を示す記述を除いた |
| クリーン構成 | 公開APIの利用方針を確認しやすい経路と自前クロールに絞った `settings.clean.toml` を追加（`docs/CLEAN-PROFILE.md`）。公開APIであっても用途・再利用の許諾は別途確認が必要 |

プロキシ・UA 変更や CAPTCHA 回避を、利用条件の問題の解決策として扱わない方針は変わりません。

## 2026-11-04の既定設定の変更（通常構成の強化）

既定の設定で 10 問を流し、各エンジンの応答を確認しました。そのうえで次のとおり変更しました。どれも API キーは不要です。

| 変更 | 対象 | 理由 |
| --- | --- | --- |
| 既定無効 | 米 Yahoo | [Yahoo 利用規約 2.4(9)](https://legal.yahoo.com/us/en/yahoo/terms/otos/index.html) は、事前の明示的な許可のない自動手段（ロボット・スクレイパー等）によるデータ取得を禁止 |
| 既定無効 | Brave、DuckDuckGo（2 件）、Yandex、Qwant、Dogpile、AndiSearch、Findborg、Fireball、NeoSearch、TuskSearch、searchmysite、Quark | 最初の問い合わせから CAPTCHA・アクセス拒否・429 を返した。サイト側が自動アクセスを拒んでいるので、送り続けない。結果も返らない |
| 既定無効 | Erowid、Luxxle、Sogou、Yep、Neocities | すべての問い合わせで失敗し、毎回タイムアウトまで検索を待たせていた |
| 既定無効 | Grokipedia | 技術文書 100 問・SealQA 254 問のどちらでも正解を 1 件も返さず、上位の枠だけを使っていた |
| 一般検索から外す | Wikibooks・Wikiquote・Wikisource・Wikispecies・Wikiversity・Wikivoyage | 一般検索の正解を 1 件も返さず、上位 10 件の枠を使っていた。上流の SearXNG でも既定無効。bang（`!wb` など）と `wikimedia` カテゴリでは引き続き使える |
| 自動補完 | DuckDuckGo → Wikipedia（opensearch API） | DuckDuckGo はボットに CAPTCHA を返す。Wikipedia は公開 API |
| Wikipedia ダンプの索引 | `wikipedia_index_path = "index-wikipedia"` | 外部への問い合わせは増えない。ディレクトリが無ければ使わない（`docs/WIKIPEDIA-INDEX.md`） |
| Mwmbl | v1 → 公式 v2 API | [Mwmbl API 規約](https://developer.mwmbl.org/terms/)は、キーなしの匿名利用（1 req/s・月 1,000 回）と商用利用を認める。結果は CC BY-NC-SA 4.0。キーがあれば `api_key` で枠が増える |
| ローカル索引の検索 | 締め切りで打ち切る | 索引の読み込みが遅いとき、検索全体を止めない |
| 自前の文書索引 | `local_index_path = "index-docs"` | 自前クローラーで作る（`docs/LOCAL-INDEX.md`）。ディレクトリが無ければ使わない |
| 公式サイトの補完 | Wikidata Query Service | 見つかった Wikipedia 記事の公式サイト・リポジトリ・arXiv を 1 回の SPARQL で引く（`src/official.rs`） |

この時点では Seznam と Bing を有効のまま残しましたが、2026-11-05の変更で既定無効にしました。
**現在のStandardは取得用途を限定した確認記録のある検索元だけを有効にします。** この記録は、すべての用途や原著作物の再利用を許可するものではありません。

Hacker News（Algolia）と Europe PMC も、自動利用についての規定を確認できませんでした。HN の API ページは規約を載せておらず、Europe PMC の規約ページは 403 を返しました。EMBL-EBI の一般規約は、他の利用者を妨げない範囲での利用を認めています。

**測定**（SealQA 254 問、URL 完全一致、直列 2 秒間隔、1 回、自前索引あり）: hit@1 70、hit@5 116、**hit@10 132（52.0%）**、MRR@10 0.352、エラー 0、中央値 1.4 s。
クリーン構成（旧`clean-legacy`）は hit@10 123、旧フル版（`full-legacy`、現在の `settings.full.toml` とは別）は 165 です。技術文書 100 問と Exa・Tavily との比較は `docs/COMPARISON-2026-11-04.md` を参照してください。旧監査で、保存済みの結果から Swisscows と Yahoo! JAPAN を除いて試算した値は hit@10 57 でした（新しい検索ではないため、直接は比べられません）。
正解が Wikipedia 以外の 58 問で取れたのは 2 問です。

## Web/HTMLスクレイパーおよび任意BYOK/APIを含む構成（`settings.full.toml`）

`full` は `standard` の全検索元に、`standard` で規約・未確認・APIキー要件により無効にしている同梱のWeb/HTMLスクレイパー（DuckDuckGo、Bing、Brave、Yahoo、Yahoo! JAPAN、NAVER、Keenable、fyndなど）と任意のBYOK/API検索元を加えたオプトイン構成です。
キー必須のAPI検索元はキー未設定時に起動時スキップされます。ローカルDB/サーバー系（SQL/MongoDB/Valkey/Solr/Elasticsearch/Meilisearch/Recoll/YaCy/Ollamaなど）、権利リスクにより既定無効とする検索元（`annas_archive`・`kickass`・`iqiyi`）、個別URL・トークン設定が必須の検索元（`apple_maps`・`cloudflareai`・`discourse`・`github_code`・`soundcloud`・`spotify`）、重複する地域版Bing、およびキャッシュ禁止規約と競合する `braveapi` は引き続き既定無効です。
**個人・家庭内・非公開の運用でも、各提供元の利用規約や権利上の制約は免除されません。** 想定する自動取得・再利用が許容されるか運用者自身で確認した上で利用してください。公開インスタンスでの運用には `standard` または `clean` を推奨します。

| 追加される検索元 | 条件 |
| --- | --- |
| `exaapi`（要 `EXA_API_KEY`） | 有料の意味検索API。料金・アカウントの枠・第三者コンテンツの権利はExaの利用条件による |
| `context_dev`（要 `CONTEXT_DEV_API_KEY` または `api_key`） | クレジット課金の検索API。2026-10-26規約で自動API利用・検証公開を許容（手法開示要）。第三者本文の権利は運用者負担 |
| `deepseek`（要 `DEEPSEEK_API_KEY` または `api_key`） | 従量課金の検索API。2026-04-29規約で外部向け製品への利用を許容。第三者本文の権利は運用者負担 |
| `braveapi`（`full` では既定無効） | 2026-09-01規約が一時保持のみ（応答キャッシュと競合）・AI評価/ベンチ禁止・利用者拘束を要求するため、個別契約を確認できる運用者オーバーレイでのみ有効化 |
| `marginalia`（要 `api_key`） | 商用従量キーは商用利用可。無料/非商用キーはCC BY-NC-SA 4.0。開発用 `public` キーは本番・ベンチ不可 |
| `perplexity`（要 `PERPLEXITY_API_KEY` または `api_key`） | 従量課金の公式 Search API（`POST api.perplexity.ai/search`、既定 `fast` 約$1/1,000回、`web` 約$5/1,000回）。自動取得時の規約ページは403のため、運用者自身で利用条件と第三者コンテンツの権利を確認のこと |
| `linkup`（要 `LINKUP_API_KEY` または `api_key`） | 従量課金の公式 Search API（`POST api.linkup.so/v1/search`、既定 `standard` 約$5/1,000回）。利用規約ページ未取得のため、運用者自身で利用条件と第三者コンテンツの権利を確認のこと |
| `tavily`（要 `TAVILY_API_KEY` または `api_key`） | クレジット課金の公式 Search API（`basic` 1、`advanced` 2クレジット/回）。規約6.5条で入力と出力がモデルの学習・改善に使われ得る。APIは利用者自身の利用に限られ、再販・共有は不可 |
| `serper`（要 `SERPER_API_KEY` または `api_key`） | クレジット課金のGoogle検索API。上限回避、複数アカウント、そのままのミラーは不可。規約はキャッシュとAI利用に触れていないため、第三者コンテンツの扱いは運用者負担 |
| `firecrawl`（要 `FIRECRAWL_API_KEY` または `api_key`） | クレジット課金の公式 Search API（`POST api.firecrawl.dev/v2/search`）。v1は2026-12-17に停止済み。商用利用は明示的に認められた範囲に限られる |

`tinysearch` は `TINYFISH_API_KEY` または `api_key` が未設定のあいだ起動時にスキップされます。2026-08-17規約は社内利用限定・第三者配布禁止のため、キーを設定する前に利用範囲を確認してください。

2026-11-04 の測定時点では、既定で無効の一般検索 58 件を 1 件ずつ 5 問で試した結果、DuckDuckGo・Brave・Mojeek・Qwant・Yandex などは最初の問い合わせから CAPTCHA・アクセス拒否・429 を返しました。`full` でこれらを有効化しても **RustXNG はこうした拒否を回避しません**（UA の偽装・CAPTCHA の突破・プロキシの切り替えはせず、指数バックオフで一時休止します）。

比較は `docs/COMPARISON-2026-11-04.md` を参照してください。

## 2026-12-26に追加した標準の検索元

いずれもキー不要の公式APIです。確認した条件は [provider-policy.json](provider-policy.json) に記録しています。

| 検索元 | 動作 | 主な条件 |
| --- | --- | --- |
| `osv` | CVE・GHSA・RUSTSEC・PYSEC・OSVなどのID、または `npm:lodash@4.17.20`・`pypi:jinja2 脆弱性` のようなパッケージの脆弱性の質問にだけ応答 | [OSV.dev API](https://google.github.io/osv.dev/api/)（現在は上限なし）。本文のライセンスは[データ提供元](https://google.github.io/osv.dev/data/)ごと |
| `nuget` | NuGet v3 検索。500ms間隔 | [検索API](https://learn.microsoft.com/en-us/nuget/api/search-query-service-resource)。データでカタログ・ミラー・フィードを作ることは規約で禁止 |
| `pub.dev` | 公式に対応している全パッケージ名の一覧を8時間キャッシュし、手元で照合。検索語は送信しない | [pub.dev API](https://pub.dev/help/api)。`/api/search` は非対応と記載されているため使わない |
| `ndl search` | 日本語（漢字・かな）、書籍、scienceカテゴリの検索に応答。1,000ms間隔 | [NDLサーチAPI](https://ndlsearch.ndl.go.jp/help/api)。CC BYで提供される蔵書（`iss-ndl-opac`）と雑誌記事索引（`zassaku`）の記録だけを残す。出典の明示が必要で、継続利用者は非営利でも連絡先の届け出が求められる。応答に数秒かかることがある |

`github` は `GITHUB_TOKEN`、`semantic_scholar` は `SEMANTIC_SCHOLAR_API_KEY`、`stackexchange` は `STACKEXCHANGE_API_KEY`
を設定すると、任意で利用します（`api_key` でも指定できます）。`GITHUB_TOKEN` が環境にあると、検索はそのトークンの利用として扱われます。
`crossref` は `mailto` を設定すると、連絡先を付けて送ります。

`full` のBYOK検索元は、対応する範囲で `include_domains`・`exclude_domains`・`max_results` を設定できます。
`perplexity` と `firecrawl` は許可と除外を同時に指定できず、`deepseek` は `site:` 演算子に変換します（`serper` は `max_results` のみ）。

## DeepSeek Search / Fetch API

`deepseek` エンジンは DeepSeek の Search API を検索先として使います。APIキーが必要で、既定では無効です。Search と Fetch は成功したリクエストごとに課金され、それぞれ QPS の上限があります。料金・上限・データの扱いは [DeepSeek の検索ガイド](https://api-docs.deepseek.com/guides/search)で確認してください。

本文取得を DeepSeek Fetch API に切り替える場合は、`settings.toml` の `[fetch]` で `provider = "deepseek"` を指定します。この場合、`read_page` と `include_raw_content` が取得対象の URL を DeepSeek へ送信します。既定の `direct` は、宛先をローカルで検証する従来の取得のままです。

## 全設定エントリの台帳

[機械可読CSV](providers.csv)は同梱設定の全192エントリ（設定上有効45、無効147）を列挙します。[一次資料の確認記録](provider-policy.json)から、
接続方式・規約URL・確認日・判断を載せます。**192件中53件は `unreviewed` のまま**で、すべて既定無効です。その他の無効な検索元には制限・登録条件などの確認記録があります。有効45件の条件付き確認と、無効な検索元の調査記録は区別します。

自動取得を拒否する、検索に失敗し続ける、設定されたXPathを解釈できない、または未確認のまま放置されていた既定無効エントリと専用アダプター（57モジュール・75エントリ）を同梱設定から削除しました。

現在の`clean`は事前に構築したローカル索引だけを検索するため、以前の公開API許可リストは使用しません。クロール済みコンテンツやWikipediaダンプの再利用条件は引き続き適用されます。外部APIが公開されていることと、RustXNGでの自動取得・保存・再配布の許可は別です。無効な検索元を含めた全件の監査が済んだわけではありません。

`enabled_in_config` は `Settings::enabled_engines` と同じ設定上の条件です。初期化成功・認証の充足・
そのリクエストのカテゴリ選択・実際の応答を保証しません。設定エントリ数と登録済みエンジン数も区別してください。
`source_url_literals_unverified` はテスト部分を除くソース内URL文字列の候補です。説明用URLやテンプレートも含み、
実際の接続先・取得方式として確認済みの値ではありません。未確認の接続先は実装を読んで台帳へ追記します。

```bash
python3 tools/provider_inventory.py
python3 tools/provider_inventory.py --check
```

今後は有効な一般検索から順に、リクエスト先、HTML/API/RSS等の取得方式、認証、レート制限、保存・再配布条件、
規約の確認日、利用者の契約範囲を確認します。必要な許可が確認できるAPI等への置換も個別に検討します。

## 評価と移行

旧SealQAでは統合後の1位結果の代表エンジンが189/254問でYahoo! JAPANでした。この件数は、
Yahoo! JAPANを外した場合の性能低下量を表すものではありません。
**その後、2026-11-04に当時の構成（`standard`・`clean-legacy`・`full-legacy`）で測定しました**（[構成別の比較・条件・限界](COMPARISON-2026-11-04.md)）。同じ254問のhit@10は、当時の`standard`が128〜132、`clean-legacy`が123、`full-legacy`が165です。現行の`full`はその後エンジン構成・休止制御を更新しているため、この165は現行構成の実測値ではありません。どの数値も検索による参考URL到達率で、回答精度や利用許諾の保証ではありません。**保存メタデータのコミットはv0.28.0のリリースコミットと一致していない**ため、リリースバイナリの再測定値とも断定しません。

新しい比較では、未見の設問、取得時刻、キャッシュ・索引の有無、プロバイダーの利用条件を記録して検証します。
元の観測は履歴として保存し、[URL照合を修正した再集計](BENCHMARK-RESCORE-2026-11-03.md)も別に公開します。

追加の認証・クォータ・帰属・保持条件は、[2026-11-05の取得先別確認記録](PROVIDER-EVIDENCE-2026-11-05.md)に記録しています。

## 2026-11-21の休止時間の変更

CAPTCHA・アクセス拒否による休止は固定期間（1日〜15日）をやめ、エンジンごとの指数バックオフにしました。
最初の休止は `[search.suspended_times]` の値（既定1時間、429は300秒）を使い、同じエンジンで繰り返すと
1時間 → 6時間 → 24時間 → 7日（上限）と延び、成功した検索でリセットされます。
休止中のエンジンは結果ページと JSON の `suspended_engines` に理由と残り秒数を表示します。
接続先や利用条件は変更していません。

## Optional OpenAlex note

`openalex` has a scoped policy record for keyless works search and now accepts an optional API key via `api_key` or `OPENALEX_API_KEY` (`Authorization: Bearer`), but remains disabled by default because OpenAlex's shared keyless quota is limited (~100 searches/day). Enable it explicitly in an operator overlay after configuring a key or verifying quota needs for your deployment.

## Optional Context.dev engine

`context_dev` is disabled in `standard` and `clean`, and enabled in `full` (skipped at startup unless `CONTEXT_DEV_API_KEY` or the engine's `api_key` is set). To enable it outside `full`, set
`CONTEXT_DEV_API_KEY` (or the engine's `api_key`) and `disabled = false` in its
`[[engines]]` entry. Calls use account credits; consult your Context account's
current limits. `results_per_page` defaults to 10 and accepts 1–100.

The engine uses the authenticated [web search API](https://docs.context.dev/api-reference/web-scraping/search.md)
with query-relevant Highlights as result snippets, falling back to descriptions
when Highlights are absent. Pagination, language, safe-search, and time-range
filters are not advertised. API access does not grant rights to
third-party source content; operators remain responsible for their use.

## Optional TinySearch engine

`tinysearch` is disabled in `standard` and `clean`, and enabled in `full` (skipped at startup unless `TINYFISH_API_KEY` or the engine's `api_key` is set). To enable it outside `full`, set
`TINYFISH_API_KEY` (or the engine's `api_key`) and `disabled = false` in its
`[[engines]]` entry.

The engine uses the authenticated [TinySearch API](https://docs.tinyfish.ai/tinysearch/api/search),
TinyFish's web search API for agents. Results use the API's snippets and, when present,
its publication dates. Paging maps pages 1–11 to the API's `page` 0–10, and time ranges map to
`recency_minutes`. Location and language are not sent, so results default to US/English;
language and safe-search filters are not advertised. Queries longer than 2,000 characters are cut
to the API's limit. Requests send `X-TF-Client-Name: rustxng`. Because TinyFish's terms restrict use
to internal business use without third-party distribution, review your scope before setting a key.
API access does not grant rights to third-party source content; operators remain responsible for
their use.
