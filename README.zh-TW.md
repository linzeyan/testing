# apitool

[English](README.md) | 正體中文

輕巧、免安裝的 Postman 風格 API 用戶端，以 Rust 與 egui 打造，專為 Citrix VDI 這類記憶體吃緊的
環境設計。解壓縮就能執行。

- **GUI、CLI、MCP 都有**：`apitool` 視窗、給 CI 用的 `apitool-cli`，以及給 LLM 用戶端的 MCP 伺服器。
- **相容 Postman**：可匯入 Postman、OpenAPI、Insomnia 與 HAR，並執行 `pm.*` 指令碼。
- **省記憶體**：大型內容會截斷或直接串流寫入磁碟；負載測試不保留回應內容。
- **適合 git**：集合以純文字 TOML 儲存；可選擇透過 GitHub 或 GitLab 儲存庫同步。

## 安裝

用 Homebrew（macOS、Linux）或 Scoop（Windows）：

```sh
brew install linzeyan/tools/apitool
```

```powershell
scoop bucket add linzeyan https://github.com/linzeyan/homebrew-tools
scoop install linzeyan/apitool
```

apitool 會自己原地更新，這會繞過套件管理工具：請把「設定 > 更新」設成「從不」，改用
`brew upgrade apitool` 或 `scoop update apitool` 升級。

或從 [Releases](https://github.com/linzeyan/testing/releases/latest) 下載對應系統的壓縮檔，解壓到
任何位置後執行 `apitool`。

| 系統 | 壓縮檔 |
|---|---|
| Windows x64 | `apitool-v<version>-x86_64-pc-windows-msvc.zip` |
| macOS（Apple 晶片） | `apitool-v<version>-aarch64-apple-darwin.tar.gz` |
| macOS（Intel） | `apitool-v<version>-x86_64-apple-darwin.tar.gz` |
| Linux x64 | `apitool-v<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `apitool-v<version>-aarch64-unknown-linux-gnu.tar.gz` |

每個壓縮檔都包含 `apitool`（GUI）與 `apitool-cli`（執行器、文件、模擬伺服器與 MCP 伺服器）。
apitool 預設每天檢查一次新版本，找到時會提供原地安裝，下次啟動生效；可在「設定 > 更新」調整
檢查頻率（從不、每次啟動、每天、每週），以及是否不經詢問直接安裝。介面支援英文與正體中文
（「設定 > 一般」）。

以 stable Rust 從原始碼建置：

```sh
cargo build --release --locked   # target/release/apitool and apitool-cli
```

### GPUI 版

`apitool-gpui` 是同一個 app 改用 [GPUI](https://gpui.rs) 繪製，取代 egui：功能與快捷鍵
都相同，給有 GPU 的電腦用，不是給 VDI 用。每次發版的壓縮檔與 egui 版並列，檔名為
`apitool-gpui-v<version>-<target>`（Windows 是 `.zip`，其他是 `.tar.gz`），內含 `apitool-gpui` 與
`apitool-cli`。它從自己的壓縮檔更新。macOS 與 Linux 上兩個版本開同一個工作區（`~/.local/share/apitool`）；
Windows 上各自使用執行檔旁的 `workspace/` 資料夾，解壓到同一個資料夾就會共用。

```sh
cargo build --release --locked -p apitool-gpui   # target/release/apitool-gpui
```

## 通訊協定

| 協定 | 說明 |
|---|---|
| HTTP | 每個請求可個別設定 HTTP 版本、重新導向、TLS 驗證、Cookie 與逾時 |
| GraphQL | 取得 schema 後，輸入查詢時會補全欄位；變數以表單填寫，查詢宣告的每個 `$變數` 一列（enum 與 Boolean 用下拉、數字可用 `{{變數}}`；input object 會列出該型別的所有欄位，勾選的欄位下再列出其巢狀欄位，只有勾選的才會送出，同 Postman），也可切成 JSON。新加入的變數或欄位預設填入該型別的隨機值，如同 gRPC 的 Fill body（關閉「填入值」則從空值開始）；變數區固定在查詢下方，中間的分隔線可拖曳調整高度，查詢再長也不會把變數擠出畫面；`subscription` 透過 WebSocket 連線（graphql-transport-ws 或較舊的 graphql-ws），逐筆串流結果。Schema 瀏覽器會列出查詢、變更與訂閱。查詢裡有多個操作時，「查詢」旁會出現選單，選擇要執行哪一個，以 `operationName` 送出。「Beautify」會把單行查詢排成每個欄位一行（含 `#` 註解的查詢不會變更） |
| WebSocket | 文字或二進位訊息：Send 旁選 Base64 或 Hex，輸入框內容解碼後以一則二進位訊息送出；收到的二進位訊息顯示大小與 hex |
| SSE | |
| Socket.IO 2、3 與 4 | URL 的路徑即 namespace，JSON 內容即 auth payload（v2 沒有 auth payload，「參數」會附在交握的查詢字串上）；「設定」可指定交握路徑（空白即 `/socket.io/`）與用戶端版本；以 `event {"json": "arg"}` 或 `["event", …]` 陣列送出，也可以在「事件」欄填事件名稱、輸入框只放參數；勾選「要求確認」會請伺服器確認收到，回覆會顯示為 `ack` 加上同一個編號 |
| MQTT 3.1.1 與 5 | 透過 TCP、TLS 或 WebSocket（`mqtt://`、`mqtts://`、`ws://`、`wss://`），詳見下方 |
| NATS | 透過 `nats://` 或 `tls://`：subject、發布與 request-reply、JetStream stream 與 key-value bucket，詳見下方 |
| gRPC | 方法來自執行時載入的 `.proto`；未指定時改用伺服器反射（v1 或 v1alpha，按 ↻ 或第一次傳送時查詢）。串流方法像 WebSocket 一樣連線；JSON 陣列內容會送出多則訊息 |

NATS：

- 連線時訂閱請求的 subject（支援 `*` 與 `>` 萬用字元，每列可選 queue group），連線中修改會即時跟著訂閱或取消。
- 從訊息面板發布到一個 subject，「標頭」分頁的列即訊息標頭，可選填回覆 subject；Request 會用自己的
  inbox 發布並顯示第一則回覆，沒人回應時會說明。
- JetStream：subject 列填了 stream 就改為讀取該 stream 已儲存的訊息（新訊息、從第一則、或從最後一則開始），
  透過暫時性的 ordered consumer，每則訊息附上序號；「JetStream 發佈」會等 stream 回覆並顯示存進哪個
  stream、第幾則；「列出 stream」顯示伺服器上的 stream。
- Key-value：Key-value 分頁可讀取、寫入、刪除 bucket 裡的 key，列出所有 key，並監看某個 key 或樣式的變更。
  結果與訊息一起出現在記錄中。
- 登入方式：驗證分頁的 Basic（使用者與密碼）或 Bearer（token），或在「設定」指定 `.creds` 檔或 NKey seed。
  不是你用 📂 選的 `.creds` 檔，把登入資料交給伺服器前會先問，和上傳檔案一樣（見「內容」）。
- `tls://` 一定使用 TLS，`nats://` 在伺服器要求時升級，採用網路設定的 CA 檔、用戶端憑證與「接受任何憑證」。
  連線一律直連，不套用代理設定。

MQTT：

- 按「連線」時訂閱請求裡的主題，連線期間修改主題也會跟著調整訂閱。
- 從訊息面板發布，可設定 QoS 與保留（retain）。MQTT 5 的屬性（內容類型、回覆主題、到期時間、
  使用者屬性）可隨訊息送出，收到的訊息也會顯示。
- 可設定遺囑訊息（主題、內容、QoS、保留；MQTT 5 另有內容類型與到期時間），隨連線一起送出。
- TLS 沿用網路設定中的 CA 檔、用戶端憑證與「接受任何憑證」選項；連線走 https 所用的同一個
  代理伺服器（http:// 或 https://），以 CONNECT 建立通道。

每種串流的紀錄都能只看收到或送出的訊息（↓ ↑），也能依文字篩選，訊息量大時也跟得上。每則訊息顯示收發當下的
本地時間（精確到毫秒），滑鼠移上去可看連線後經過的秒數。訊息輸入框在連線前
就會出現，可以先寫好訊息，「送出」會等到連線後才能按。送不出去的訊息（JSON 解析失敗、Base64 打錯）會在
輸入框下方說明原因。「送出」下方的書籤圖示會把輸入的訊息存進請求；旁邊的清單可把存過的訊息放回輸入框。
點一則訊息會在下方顯示可複製的內容，即使前面帶有主題或事件名稱（`chat {…}`）也會以縮排後的 JSON 呈現；按 × 關閉。

## 請求

**內容**

- JSON（可美化，或壓縮成一行）；文字（選 Text、XML、HTML 或 JavaScript 會設定對應的 Content-Type；XML 可美化）；表單；
  multipart（值寫 `@path` 即上傳該檔案；每一列的 📂 都能直接選檔）。
- 不是你自己選取或拖放的檔案（例如匯入的集合裡寫的），送出前會先問：哪個檔案、送到哪台主機。答案只
  留在這台電腦，只對這個檔案與這台主機有效；別人給你的工作區不會帶來有效的答案，Linux 除外
  （見「工作區與資料」）。工作區 `files/` 資料夾裡的檔案不會問。
- 網路上的檔案（`\\server\share\…`）要先在視窗中用資料夾按鈕選過它，或選過同一個共用資料夾裡的其他檔案，
  才會讀取。`.proto` 與它的匯入資料夾、Map Local，以及網路設定的 CA 檔、用戶端憑證與 PAC 指令碼也一樣。
- 二進位：原樣送出檔案（從磁碟串流讀取，依副檔名判斷類型），或貼上 Base64（標準或 URL-safe）／hex，
  送出時解碼成位元組。下方顯示解碼後的大小，格式錯誤以橘色標示；兩者互切時位元組不變。
- GraphQL 是獨立的請求類型（方法清單中的 GRAPHQL），不是內容類型。GraphQL 請求換成其他方法時，
  查詢會變成實際送出的 JSON 內容；換回來時再從中讀回查詢。
- 超過 128 KB 的文字（在內容、指令碼、範例或 Postman 匯入框中）會保留並照常送出，但不會排版
  供編輯：曾有 10 MB 的內容光是顯示就用掉 3.6 GB 記憶體。

**參數、標頭與變數**

- 每個參數、標頭與表單欄位都能加說明；「批次編輯」以 `key: value` 逐行編輯這些表格。表格填了
  內容後，欄位上方仍會顯示 Key / Value / Description 標題。
- 沒有任何地方定義的 `{{變數}}` 會列在請求分頁旁，按「在 … 定義…」即可加到目前的環境（或全域變數）。
- 路徑變數：`/users/:id`（或從 Swagger UI 複製來的 OpenAPI 寫法 `/users/{id}`）會在「參數」下產生一列 `id`，在網址列上色，傳送時代入；Postman 匯入與匯出都會保留。
- 在可用 `{{變數}}` 的輸入框中選取文字後按右鍵：剪下、複製、貼上、URI 元件編碼或解碼，或把它
  存成變數（新增或既有的，存在目前的環境或全域變數中）；和 Postman 一樣，原本的文字維持不變。
  新增的變數預設為機密（只存在這台電腦），取消勾選「機密」則存到共用的一側。
- 輸入時自動完成標頭名稱與 Content-Type 值。「標頭」分頁可展開查看傳送時自動加上的標頭（Host、
  驗證、Content-Type…），與表格同欄對齊，憑證會遮蔽，並標出各自的來源；「修改預設值…」會開啟「設定 > 網路」，在那裡設定 User-Agent、
  Accept 與 gzip 的 Accept-Encoding，套用到所有沒有自行設定的請求。User-Agent 留空則不送出；
  Accept 留空仍會送出 `*/*`，因為 HTTP 用戶端一定會加上。
- 支援 Postman 全部 120 個動態變數（`{{$guid}}`、`{{$timestamp}}`、`{{$randomEmail}}`、
  `{{$randomBankAccountIban}}`…），每次使用都產生新值；輸入 `{{email` 會自動完成為
  `$randomEmail`。
- `{{?name}}` 提示變數：傳送時詢問，只保留到 apitool 關閉；Insomnia 的 `{% prompt %}` 會匯入成
  這種變數。
- 快速檢視（環境旁的眼睛圖示）會在側邊停駐一個面板，列出所有可用的變數，依環境、資料夾、全域
  分組，被覆蓋的會加刪除線。環境與全域變數可直接修改：Enter 保留，Esc 還原。秘密變數的值顯示為圓點，
  按面板上的眼睛圖示才會顯示，環境編輯視窗也一樣。
- 環境選單可直接編輯任一環境（✎），不必先切換過去；選單最後是「新增環境」。
- 環境可以設定顏色（例如 prod 設紅色），顯示在環境選單上，並在視窗頂端加一條色帶。
- 點集合或資料夾即開啟它的頁面（分頁列顯示「集合：x」，`Ctrl+S` 儲存）：變數、參數、標頭、驗證、
  指令碼、設定與文件，由其中所有請求共用，相當於 Postman 的集合與資料夾設定。環境編輯器有同樣的分頁，
  作用於該環境啟用時的所有請求；全域變數的也一樣，作用於所有請求。
- 請求依序繼承全域、目前環境，再由集合往內的每一層資料夾：
  - 指令碼：全部都跑，外層先、請求自己的最後（pre-request 與 tests 皆同）；出錯時會標出來自哪個資料夾或環境。
  - 驗證：取最近一層設定的，除非請求自己有設定。「繼承上層」會標出來源，點一下即開啟該處。
  - 標頭與參數：以灰字列在請求的分頁並標出來源，「覆寫」可複製一份到請求上編輯。離請求較近的同名列會
    取代它（標頭名稱不分大小寫），未勾選的同名列則把它排除。驗證已設定的標頭不會重複加入，表單 body 也不加
    Content-Type；MQTT 兩者都不帶，gRPC 不帶參數。指令碼可在 `pm.request` 看到並移除它們。
  - 設定：逐項繼承，來自上層的標示「來自 …」；請求自己設定的有 ↺ 可改回繼承值。「改用繼承的設定」全部重設。
- 同名變數取離請求最近的值：全域 < 環境 < 集合 < 資料夾（內層優先）< 執行時的資料列 < `pm.variables`。
  與 Insomnia、Hoppscotch 相同；Postman 則是環境優先於集合。

**網路**（設定 > 網路；狀態列顯示目前的代理伺服器，點一下即可開啟）。變更按「套用」（或 Enter）才生效；
沒套用就關閉設定，變更會被捨棄。

- 代理伺服器：http、https 與 SOCKS（`socks5h://host:1080`）、PAC（含 `SOCKS`/`SOCKS5` 項目）
  與 WPAD。
- 自訂 CA；用戶端憑證支援 PEM 或 PFX/P12，可設一個預設憑證，再依主機個別指定（`api.corp.com`、
  `*.corp.com`、`host:8443`）。
- 和瀏覽器一樣的 Cookie jar，附管理介面。

**傳送**

- 在 URL 列貼上 curl 指令即可匯入。
- 「傳送 ⏷ > 傳送並下載…」把成功的回應直接串流寫入檔案，再大都可以；失敗或取消時不會留下
  不完整的檔案。
- 「傳送 ⏷ > 每隔一段時間重送」依設定的秒數重複傳送，同一時間只會有一個請求在跑，直到按
  「停止重送」、取消或切換到其他分頁為止。
- 請求的「設定」，同 Postman：遇到 301、302、303 時保留原本的方法與內容；重新導向到其他主機時
  保留 Authorization；重新導向時移除 Referer；停用 TLS 1.2 或 1.3；指定提供的加密套件；伺服器
  回傳格式不正確的標頭時，可關閉嚴格 HTTP 解析。Postman 的 `protocolProfileBehavior` 與 curl 的
  `--post301`、`--location-trusted`、`--tlsv1.3`、`--ciphers` 都會帶上這些設定。
- 每種請求都有「設定」分頁，只列出該用戶端用得到的項目：適用時的憑證驗證、Cookie、TLS 版本
  與加密套件；WebSocket 與 Socket.IO 的交握逾時；SSE 等待串流開始的時間；gRPC 的期限（也以
  `grpc-timeout` 告知伺服器）與在回應中列出預設值欄位；MQTT 的連線逾時；以及 WebSocket、
  Socket.IO、gRPC、MQTT 可接收的訊息大小上限。WebSocket、Socket.IO、SSE、MQTT 的連線若不是按
  「中斷連線」而結束，可依設定的次數與間隔連續重新連線，也可以改成每次把間隔加倍並加上
  jitter：SSE 會以 `Last-Event-ID` 送出最後的事件 ID，MQTT 會重新訂閱主題。
- 每種請求只顯示用得到的分頁；開啟另一種請求時，會從它的第一個分頁開始，而不是停在上一個請求所在的分頁。
  GraphQL 一開就是查詢（Query）；WebSocket 與 SSE 沒有 Body
  （交握只是一般的 GET），且與 Socket.IO、MQTT 一樣沒有腳本、Vars、Asserts（串流不會執行它們）；
  gRPC 有 JSON 的 Message 與 Metadata，但沒有 Params（URL 就是伺服器）。Socket.IO 的 JSON body
  即驗證酬載（Auth payload）。驗證方式只列出該種請求送得出的（MQTT 只有 Basic）。請求從 GraphQL
  改成串流或 gRPC 時，留下的查詢會被捨棄，不會被送出。

## 驗證

| 類型 | 說明 |
|---|---|
| Bearer、Basic、Digest | |
| API 金鑰 | 放在標頭或查詢字串 |
| AWS Signature v4 | 每次傳送都對最終的 URL、標頭與內容簽章；支援 S3 與 session token；與 Postman 的 awsv4 雙向互通 |
| OAuth 1.0a | HMAC-SHA1/256/512、RSA-SHA256/512、PLAINTEXT；對方法、URL、查詢字串與表單內容簽章；可從 Postman 與 Insomnia 匯入 |
| JWT Bearer | HS/RS/PS/ES 256–512 與 EdDSA；每次傳送時以含變數的 JSON payload 簽發；可用 JSON 加入其他標頭欄位（`kid` 等）；HS 秘密可用 Base64 提供；可改用 Bearer 以外的前綴，或改以查詢參數送出；與 Postman 的 jwt 雙向互通 |
| OAuth 2.0 | Client credentials、password、implicit，以及搭配 PKCE 的 authorization code；client ID 與 secret 可放在 token 請求的內容中，或以 Basic 標頭送出（從 Postman、Insomnia 匯入時會沿用原本的設定） |
| Hawk | SHA-256 或 SHA-1，每次傳送都用新的 nonce 與時間戳記，可選擇納入內容雜湊；與 Postman 雙向互通，可從 Insomnia 匯入 |
| Akamai EdgeGrid | 對方法、URL、指定的標頭與 POST 內容簽章；與 Postman 雙向互通 |
| NTLM | 透過 HTTP/1.1 的 NTLMv2，挑戰與回應走同一條連線；經由代理伺服器時只支援 https:// |

使用 authorization code 與 implicit 時，按傳送會開啟瀏覽器登入，並在 127.0.0.1 接收重新導向。
token 過期時，若提供者有給 refresh token 就自動換新，不必重新登入。token 存在工作區中，重新
啟動後仍然有效。驗證分頁會顯示目前的 token 與到期時間，可複製或清除（清除後下次傳送會從頭登入）。

機密欄位（密碼、client secret、金鑰）預設遮蔽，按眼睛圖示才顯示；值若是 `{{變數}}` 則照常顯示並可
自動完成。匯入時沒帶演算法的，採用 Postman 的預設值（JWT 為 HS256）。

## 指令碼與測試

Postman 風格的請求前與測試指令碼，預設是空的，由你自己撰寫（「插入範本」與「程式碼片段」可以
幫你填入一些）。指令碼可以是 JavaScript 或 TypeScript，不用切換：無法當 JavaScript 解析的會先拿掉型別
（內建 sucrase；enum 轉成物件）再執行，錯誤行號仍對應你寫的那一行。不做型別檢查。

- `pm.*`、chai、`jsonSchema`、`pm.variables.replaceIn`。
- 可 `require` Postman 沙箱的模組（crypto-js、lodash、moment、uuid、tv4、chai），另有
  `atob`/`btoa`、tweetnacl 與 `@noble/ed25519`（Ed25519 簽章，v2 與 v3 的寫法都可以，SHA-512
  由 `@noble/hashes/sha2` 提供）；每個模組在被 require 時才載入。
  `pm.require('npm:tweetnacl@1.0.3')` 載入內建的那份；其他 npm 套件不會下載。
- `Buffer`（hex、base64、base64url、latin1、utf8）、`TextEncoder`/`TextDecoder`，以及
  `crypto.getRandomValues`、`crypto.randomUUID`、`crypto.subtle.digest`。
- `pm.request.body.raw` 讀取 JSON 或文字 body，`pm.request.body.update(text)` 在送出前改寫它，
  例如加上簽章。
- 指令碼丟出錯誤（包括其中的 async 函式）就不送出請求，並顯示錯誤種類與行號。
- `pm.cookies` 與 `pm.cookies.jar()` 讀寫傳送時所用的同一個 Cookie jar，但只限請求自己的網站（它的主機
  與底下的子網域）會收到的 Cookie；`pm.sendRequest` 送到其他網站時，不會帶上該網站已存的 Cookie。
- `pm.sendRequest` 支援 callback 或 `await`，走同一套用戶端，例如先取得 token。
- 在執行器中，`pm.execution.setNextRequest(name)`（或 `postman.setNextRequest`）可跳轉或迴圈，
  傳入 `null` 則停止；`pm.execution.skipRequest()` 會跳過這個請求。

不寫 JavaScript：

- 「斷言」分頁，作法同 Bruno：例如 `res.status` `eq 200`、`res.body.items` `length 3`、
  `res.headers['content-type']` `contains json`。共 28 種運算子，右側可用 `{{variables}}`；
  每一列就是一筆測試結果。
- 「回應變數」分頁，即 Bruno 的 post-response vars：`token` `res.body.access_token` 會在收到回應後、
  指令碼與斷言之前，把 `token` 存進選定的環境；登入取得的 token 不必寫 JavaScript 就能交給後面的
  請求。失敗或取不到值的列會出現在「測試」下。
- 回應後「程式碼片段」選單中的「回應符合 schema」，會依回應產生 `jsonSchema` 契約測試（陣列
  元素合併；只有部分元素才有的鍵設為選填）。

回應的「測試」分頁一直都在（還沒有測試執行時，會說明可以在哪裡加入），可依「全部 / 通過 / 失敗」
篩選，並顯示各自的數量。

## 回應

**閱讀**

- JSON 有語法上色與行號，美化後的物件與陣列可以摺疊（搜尋命中摺疊區時會自動展開）。自動換行
  會在字詞之間斷行。
- 「美化 / 原始」：XML 回應也會縮排；選了「原始」之後，同一種 Content-Type 會記住這個選擇。
- 以 JSONPath 篩選（`$.items[*].id`、`..id`、`$.items[?(@.price < 10 && @.tag == 'x')]`），
  XML 則用 XPath（`//item[@id='b']/name/text()`，忽略命名空間前綴）。最近用過的 10 筆可從
  「最近」叫回；「儲存…」仍會寫出完整內容。Pretty 的 JSON 裡，點行號左邊的 `+` 就篩選出每個
  項目的同一個值，例如 `$.data.items[*].market.createdAt`。
- 尋找（Ctrl+F）：可選大小寫須相符、全字相符或規則運算式；最多計數到 10 000 筆。
  重新傳送同一個請求時，篩選與尋找的內容會保留。
- PNG、JPEG、GIF（第一格）、WebP 直接顯示為圖片，SVG 也可以（「預覽」，位於「美化」與「原始」旁），PDF 逐頁
  顯示；其他二進位內容顯示大小與「儲存到檔案…」按鈕。「在瀏覽器開啟」可開啟 HTML、PDF 或 SVG（PDF 用系統的檢視器）。

**細節**

- 滑鼠停在狀態碼上會說明其意義；停在耗時上會拆解 DNS 查詢、TCP 連線、TLS 交握、等待（TTFB）
  與下載；停在大小上會分列標頭與內容。
- 「時間軸」分頁：實際送出的請求（含 HTTP 用戶端自動加上的標頭與 jar 中的 Cookie）、每一次
  重新導向、對端位址，以及時間花在哪裡（DNS、TCP、TLS、TTFB、下載）。
- 「Cookie」分頁：回應設定了哪些 Cookie，呈現方式與 jar 保存的一致：沒有 Domain 時顯示主機，
  沒有 Path 時顯示 URL 所在的目錄，Max-Age 換算成時間，並列出 HttpOnly、Secure 與 SameSite
  旗標。網域屬於其他網站的 Cookie 會被拒收，不會列出。

**保存**

- 「儲存…」把內容寫入檔案（二進位內容逐位元組原樣寫出）。
- 在回應內容中選取文字後按右鍵，可設為變數，用法和請求的輸入框相同。
- 回應列的「歷史紀錄」選單：每個請求最近 10 筆回應，各列出狀態碼、耗時與大小，存在磁碟上，
  每筆最多保留 1 MiB 內容（可在「設定 > 一般 > 回應歷史」關閉）。
  另有請求歷史紀錄與已儲存的回應範例；範例只有按「存為範例」才會保留。
- 側邊欄的「歷史紀錄」：每次傳送都標出是多久以前，可依名稱或 URL 篩選；點一下即可叫回當時送出的內容。

**大型內容**：超過 5 MiB 的文字內容會先停在「仍然顯示 / 儲存到檔案…」；超過 16 MiB 的內容只
保留開頭，以節省記憶體。要完整保存請用「傳送並下載…」。

## 集合、分頁與版面

**樹狀清單**

- 可依名稱篩選。每個請求那一列會顯示最後一次的狀態碼。
- 名稱不必唯一：同一個資料夾裡的兩個請求可以同名，不論 method 是否相同。每個請求以 id
  （UUID v7）保存，`collections/` 裡的檔名就是這個 id；名稱只是其中一個欄位，可以用任何字元。
- 資料夾選單 >「請求排序」：不排序（依手動排列，預設）、建立時間、修改時間、名稱、類型（所有 HTTP 方法算一類，其後依序是 GraphQL、WebSocket、SSE、gRPC、MQTT、Socket.IO）或方法（每個 HTTP 方法各算一類，GET 在 POST 前，照一般列法），可遞增或遞減；同一類裡依名稱排。
  只排這個資料夾自己的請求；裡面的子資料夾各有各的設定。
- 把請求或資料夾拖到某個資料夾上（或樹狀清單下方的空白處）即可移動，已開啟的分頁會跟著走；
  拖到某一列的上緣或下緣，則放到該列之前或之後。順序記錄在 `.folder.toml`；從 Postman 與
  Insomnia 匯入時保留原本的順序。
- 滑鼠移到某一列時出現的 ⋯，開啟的選單和按右鍵相同。資料夾的選單第一項是「執行集合」或「執行資料夾」，請求的是
  「在新分頁開啟」，目前顯示的分頁（包括預覽分頁）會保留。
- 新請求會放進樹狀清單中最後點選的資料夾，否則放在目前開啟的請求旁邊；建立對話框中可以改選
  其他資料夾。
- 「儲存 ⏷ > 另存為…」把修改存成新請求（`folder/name`），原請求維持已儲存的內容。
- `folder › request` 麵包屑導覽，點其中的資料夾可開啟其設定；在請求名稱上按兩下可重新命名。
- 「設定 > 一般 > 複製時包含」決定複製請求或資料夾時要帶走哪些內容：標頭、內容、驗證、指令碼、回應變數、斷言、
  設定、範例、文件、已存的訊息，預設全部勾選，取消勾選的就不複製。名稱、方法與 URL 一定會複製，回應歷史一律不複製。

**分頁**：在樹狀清單點一下是預覽；按兩下、開始編輯或開始使用（送出、連線、壓力測試），分頁就會固定下來。中鍵點擊可關閉分頁。
在分頁上按右鍵可複製一份，或關閉其他分頁、右側分頁或所有分頁，有未儲存變更的分頁會保持開啟。
關閉 apitool 時不會詢問是否儲存：未儲存的變更下次開啟時會回到原分頁，仍是未儲存狀態。每次編輯後約兩秒也會暫存一次，
當機或工作階段結束時最多只少這幾秒。

**版面**：回應預設在請求右側；視窗寬度不夠排兩欄時改為上下堆疊，拉寬後恢復（期間「左右並排」
按鈕會變灰）。狀態列的「回應在下方」與「左右並排」二選一決定回應的位置，「側邊欄」可收起樹狀清單；
側邊欄拖不到比它的按鈕還窄。上下堆疊時，請求佔大部分高度。回應右上的 ⌄（或 `Ctrl+J`）可把回應收成
請求下方的一列，仍顯示上次的狀態碼、時間與大小；左右並排時則是 › 往右收成一條，只顯示狀態碼。
三者在重新啟動後都會保留，視窗的大小、位置與是否最大化也是。螢幕放不下預設大小的視窗時，會自動最大化。
收起側邊欄時，環境選單會移到分頁列的右端。
Windows 與 Linux 的視窗預設沒有標題列：最小化、最大化、關閉在分頁列右端，分頁列空白處可拖曳視窗，按兩下可最大化。
「設定 > 一般 > 標題列」可改回系統的標題列；GPUI 版在 Windows 上要重新啟動才會改變。
狀態列的訊息幾秒後淡出；錯誤則以紅字顯示在狀態列最右邊，直到按 × 關閉。送出失敗也會顯示在那裡（附請求名稱），直到下一次送出。

## 鍵盤快捷鍵

macOS 上 Ctrl 換成 ⌘（切換分頁除外）。尚未傳送任何請求前，回應窗格會列出常用的幾個，其餘按 `Ctrl+/` 查看。

macOS 上這些快捷鍵也列在系統選單列（檔案、編輯、請求、檢視），分頁列與標題列同一排，空白處可拖曳視窗。

| 動作 | 按鍵 |
|---|---|
| 傳送請求 | `Ctrl+Enter` |
| 傳送並下載… | `Ctrl+Shift+Enter` |
| 儲存變更 | `Ctrl+S` |
| 另存為… | `Ctrl+Shift+S` |
| 前往請求、資料夾或動作 | `Ctrl+K` |
| 新增請求 | `Ctrl+N` |
| 新增集合 | `Ctrl+Shift+N` |
| 匯入… | `Ctrl+O` |
| 複製一份請求或資料夾 | `Ctrl+D` |
| 重新命名樹狀清單中點選的資料夾，否則重新命名開啟中的請求 | `F2` |
| 刪除樹狀清單中選取或點選的項目 | `Delete`（macOS 為 `⌘⌫`） |
| 選取 URL | `Ctrl+L` |
| 程式碼 | `Ctrl+Shift+G` |
| 編輯環境 | `Ctrl+E` |
| 在回應中尋找 | `Ctrl+F` |
| 關閉分頁 | `Ctrl+W` |
| 重新開啟關閉的分頁（回到原位置） | `Ctrl+Shift+T` |
| 下一個 / 上一個分頁 | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| 跳到第 1–8 個分頁、最後一個 | `Ctrl+1`…`9` |
| 側邊欄 | `Ctrl+\` |
| 左右並排 | `Ctrl+Alt+V` |
| 顯示或隱藏回應 | `Ctrl+J` |
| 放大 / 縮小文字 | `Ctrl+=` / `Ctrl+-` |
| 預設文字大小 | `Ctrl+0` |
| 鍵盤快捷鍵 | `Ctrl+/` |

程式碼編輯器（JSON 等本文、指令碼、GraphQL 查詢與變數、JWT 各段）有 VSCode 的按鍵；焦點在編輯器時，
這些按鍵優先給編輯器：

| 動作 | 按鍵 |
|---|---|
| 尋找、取代（編輯器右上角的浮動框：大小寫相符、全字相符、規則運算式，取代可用 `$1`；`Enter` / `Shift+Enter` 逐一跳） | `Ctrl+F`、`Ctrl+H`（macOS 為 `⌥⌘F`） |
| 切換行註解 / 區塊註解 | `Ctrl+/` / `Shift+Alt+A` |
| 格式化（JSON、XML、GraphQL；JavaScript 與 TypeScript 用 js-beautify） | `Shift+Alt+F` |
| 上下移動行 | `Alt+↑` / `Alt+↓` |
| 向上 / 向下複製行 | `Shift+Alt+↑` / `Shift+Alt+↓` |
| 刪除行 | `Ctrl+Shift+K` |
| 增加 / 減少縮排（選取多行時 Tab 與 `Shift+Tab` 也可以） | `Ctrl+]` / `Ctrl+[` |
| 沒有選取時複製或剪下整行 | `Ctrl+C` / `Ctrl+X` |

Enter 會沿用該行的縮排，在 `{`、`[`、`(` 之後再多一層；Tab 依文字本身的縮排單位（除非文字用 tab，否則是空格）。
不支援多游標：egui 的文字欄位只有一個選取範圍。

Ctrl+K 可依資料夾與名稱（依序打出其中幾個字母即可）或 URL 的片段找請求、找資料夾（開啟其設定）或環境，也能
執行按鈕的功能（新增請求、網路設定、Cookie、左右並排…）。什麼都沒輸入時，會先列出開啟中的分頁，
接著是環境與動作。

## 匯入與匯出

從樹狀清單上方的匯入圖示匯入（也可用「⋯ > 匯入…」、`Ctrl+O`，或空白樹狀清單裡的「匯入…」）：
貼上內容、輸入路徑，或直接把檔案（或資料夾）拖進來。

| 格式 | 匯入內容 |
|---|---|
| curl | 改為直接貼到 URL 列 |
| Postman v2.1 | 集合、環境或全域變數 |
| Postman v3（Native Git、Postman CLI） | 一個集合的 YAML 資料夾，或整個工作區資料夾連同其中的集合、環境與全域變數（「選擇資料夾…」）；也可匯入單一 v3 文件。支援 HTTP、GraphQL、gRPC、WebSocket、Socket.IO 與 MQTT 請求，以及資料夾的驗證、變數、指令碼、範例與存下的訊息。已存在的全域變數保留原值；MCP 與 LLM 請求、spec、flow、mock 會列為未匯入 |
| OpenAPI 3 / Swagger 2（JSON 或 YAML） | 每個 operation 一個請求、每個 tag 一個資料夾；`{{baseUrl}}` 取自 server，驗證取自 security scheme，內容與已儲存範例取自 schema，因此匯入後模擬伺服器馬上就能回應 |
| Insomnia v4 JSON / v5 YAML | 資料夾及其標頭、驗證與指令碼；`{{ _.x }}` 轉為 `{{x}}`；base environment 成為集合變數，每個 sub-environment 成為一個環境 |
| 瀏覽器開發者工具的 HAR | 每個主機一個資料夾，每筆回應保留為該請求的範例 |

匯入後對話框會留著，在傳送任何請求之前說明一起匯入了幾個指令碼、幾個指到這台電腦檔案的路徑，
以及哪些內容未能照原樣匯入。都沒有就直接關閉。

在資料夾或集合上按右鍵 >「複製為」或「匯出」，可以轉成其他工具能匯入的各種格式：

| 格式 | 內容 | 可匯入的工具 |
|---|---|---|
| Postman 集合 v2.1 | 資料夾、驗證、指令碼、變數、設定、範例；資料夾的標頭與參數（Postman 資料夾沒有）寫成其 pre-request 指令碼開頭幾行，匯入時還原為表格列；不含 WebSocket、SSE、gRPC | Postman、Hoppscotch、Insomnia、Bruno、Yaak、Restfox、Yaade |
| Insomnia v4 | 資料夾及其變數、標頭、驗證、指令碼，含 WebSocket；集合的變數成為基礎環境，驗證與指令碼放在直屬項目上 | Insomnia、Hoppscotch、Bruno、Yaak、Restfox |
| OpenAPI 3.1、Markdown | API 文件，見下方 | |
| HAR 1.2 | 每個請求實際送出的樣子，變數已代入，第一個已儲存範例當作回應 | Hoppscotch、Insomnia、瀏覽器開發者工具 |
| cURL | 每個請求實際送出的樣子，一個指令配一行註解標明名稱 | 各工具的 cURL 匯入、shell |

環境可在其編輯視窗「複製為 Postman 環境」，秘密變數會成為 Postman 的 secret 類型。

「</> 程式碼」可將請求轉成 curl、wget、HTTPie、PowerShell、原始 HTTP、Python、fetch、axios、Go、
Java、C#、PHP、Ruby、Rust、Swift 或 Kotlin。二進位內容會讀入對應的檔案，而 `--data-binary @file`
貼回 URL 列時也會還原成二進位內容。串流類請求會產生各自用戶端的程式碼；上次選的語言會在不同
類型的請求之間沿用。過長的行不換行，可以左右捲動。

| 類型 | 用戶端 |
|---|---|
| SSE | curl、fetch、requests、Go |
| WebSocket | websocat、瀏覽器、ws、websockets、gorilla |
| Socket.IO | socket.io-client、python-socketio |
| MQTT | mosquitto、paho-mqtt、mqtt.js、paho Go |
| NATS | `nats` CLI |
| gRPC | grpcurl、grpc-js、grpcio，依方法的串流形式產生 |

說明以 Markdown 撰寫在請求或資料夾的「文件」分頁；按「預覽」可看到排版後的樣子，其中的連結會在瀏覽器開啟。

API 文件由請求與資料夾的說明及已儲存的範例產生：在資料夾上按右鍵（或集合上方的「更多」）>
「複製為」或「匯出」> Markdown 或 OpenAPI，或執行
`apitool-cli docs`。OpenAPI 3.1 文件（YAML；檔名為 .json 時輸出 JSON）匯入後會還原成同樣的
請求：server 取自 `{{baseUrl}}` 與資料夾裡的值，`:id` 與 `{{變數}}` 路徑段落成為 path 參數，
停用的 query 參數標為選填，每個子資料夾一個 tag，內容與已儲存的範例附上依內容推得的 schema，
驗證只寫成 security scheme，不含任何憑證。串流、gRPC，以及同一方法與路徑的第二個請求會略過並
計數。

## 執行器、負載測試與模擬伺服器

- **集合執行器**：可搭配 CSV 或 JSON 資料。開啟後在分頁列尾端顯示為「執行：」標籤；開啟請求時
  執行仍在那裡繼續，按標籤上的 × 會停止執行並關閉結果。統計涵蓋每一列資料；結果清單保留所有失敗項目與最近
  1000 筆結果。勾選要執行的請求，拖曳調整順序（依資料夾記在這台電腦；↺ 恢復成樹狀清單的順序）。
  「遇到第一個失敗就停止」會在該處結束執行。匯出圖示可把結果存成 JUnit XML。
  選項同 Postman：保留執行中設定的變數值（關閉時環境與全域變數維持原樣）、從空的 Cookie jar
  開始、執行後儲存 Cookie、保留每個回應（內容最多 32 KiB）供從結果開啟。「再執行一次」以相同的
  請求、順序與選項重跑目前顯示的那次執行。
- **負載測試**窗格：回應內容讀取後即丟棄，因此模擬的使用者再多也不佔記憶體。
- **模擬伺服器**：以已儲存的範例回應；在資料夾上按右鍵 >「啟動模擬伺服器」，或執行
  `apitool-cli mock`。請求帶上 `x-mock-response-name` 或 `x-mock-response-code` 標頭，可指定
  要回應哪個範例。

## 擷取

按狀態列的「擷取」（或在 Ctrl+K 選「擷取流量」）開啟類似 Proxyman、Charles 的窗格。按「開始擷取」，
再把顯示的位址 `127.0.0.1:9090`（連接埠在「開始擷取」旁設定，存在工作區；被佔用時改用其他空閒的埠，狀態列會說明）
設為應用程式的 HTTP 或 SOCKS（4、4a、5，不需登入）代理，兩者共用同一個埠；或勾選「設為系統代理」
讓系統的 HTTP 與 HTTPS 代理指向這裡（Windows 的網際網路選項、macOS 的各個網路服務；期間會關閉代理指令碼與自動偵測），
狀態列此時會顯示「擷取中：…，已設為系統代理」。網路設定的代理為「系統」時，apitool 自己的請求也會經過它；
擷取本身則照設為系統代理之前的方式轉送。停止擷取、關閉擷取或結束 apitool 時會還原原本的設定；若 apitool 當掉，
下次啟動時會還原。啟動時才讀系統代理的應用程式（Telegram、shell 的 `HTTPS_PROXY`）可能要重新啟動才會生效；
curl 則完全不讀系統代理。
預設只監聽 127.0.0.1；開始前勾選「也接受其他裝置」則監聽所有網路介面，WSL、虛擬機或手機可用這台電腦的
區網位址連線（畫面會顯示；WSL 2 用 Windows 主機的位址，也就是預設閘道，若用 mirrored 網路模式則直接用 127.0.0.1）。
此時任何連得到這台電腦的人都能透過它送出請求，Windows 也可能詢問是否允許 apitool 接受連線。
送出的請求會以 apitool 自己的網路設定（代理、CA 與用戶端憑證）轉送，並逐列顯示：時間、方法、狀態、
耗時、大小、URL。點一列會在下方展開雙方的標頭與內容；「開成請求」把它存成新請求，回應存為範例。
匯出圖示把所有流量寫成 HAR。HTTPS 以通道方式直接通過，只顯示主機與雙向的位元組數；勾選「解密 HTTPS」
後，每個主機改用 apitool 自己的 CA 簽發的憑證（CA 只建立一次並存在工作區，私鑰如同機密值一樣加密保存），
其中的請求就和一般請求一樣顯示。每張憑證都指向由擷取本身提供的 CRL（由 CA 簽署、不撤銷任何憑證），
因為 Windows 的 TLS（curl、git、.NET）查不到撤銷狀態就會拒絕憑證（`CRYPT_E_NO_REVOCATION_CHECK`）。
SOCKS 通道裡的明文 HTTP 也會顯示成流量；既不是 HTTP 也不是 TLS 的（例如 Telegram 自己的協定）以通道方式通過。「匯出 CA 憑證…」把 CA 存成 .crt 檔，供加入系統或應用程式的受信任
根憑證；不信任它的應用程式會連線失敗，通道那一列會說明原因。解密時會出現「信任 apitool 的 CA」，列出
macOS、Windows、Linux 與 WSL、Firefox、命令列工具（Node、Python、curl、Java）和手機的步驟，每一項都附上
移除方式，指令會帶入匯出的檔案，點一下就能複製。應用程式支援 HTTP/2 時，解密後的連線就使用 HTTP/2，
因此 gRPC 也能通過，包括它的 trailers；送往 http:// 伺服器的 gRPC（h2c）也一樣。WebSocket（與 Socket.IO）
也能通過，每條連線一筆流量，附雙向的位元組數。經過它的 MQTT（3.1、3.1.1 與 5）會列為 MQTT 流量，
雙向逐一列出封包：CONNECT 的 client ID、登入資訊與遺囑，每則 PUBLISH 的 topic、QoS 與訊息（依 MQTT 5 的
content type 顯示），每個訂閱要求與獲准的內容，確認封包與具名的 reason code，以及 MQTT 5 的 properties
（以 alias 送出的 topic 會還原成 topic 名稱）。解密時 mqtts 也一樣能讀，並以 apitool 的網路設定透過 TLS
連到 broker；MQTT over WebSocket（`mqtt` subprotocol）亦同。CONNECT tunnel 裡的 ws:// 跟其中的明文
HTTP 一樣，要勾選「解密 HTTPS」才讀得到。gzip、deflate、br 壓縮的內容會
解開顯示。最多保留最近 1000 筆流量，每個內容保留前 256 KiB。

規則（同 Proxyman 的工具）會套用到 URL 符合的每筆流量（URL 中任意位置符合即可，`*` 代表任意部分），
由上往下套用，並存在工作區：**對應本機檔案**以檔案內容回應、不會送到伺服器；**改送其他伺服器**改送到
另一台伺服器（換掉 scheme、主機與埠，路徑與查詢字串不變）；**請求標頭**與**回應標頭**設定一個標頭，
值留空即移除；**限速**先讓請求等待，再讓回應最快以指定的 KiB/s 傳回；**中斷點**在請求送出前、
回應交給應用程式前（包括對應本機檔案的回應），或兩者都暫停。暫停的流量以文字顯示在面板頂端（第一行、每行一個標頭、一個空行、
內文）：編輯後按**繼續**依文字送出，按**中止**則回給應用程式 502。二進位內文除非蓋掉它的說明文字，
否則原樣送出；按停止會丟棄所有暫停中的流量。被規則改過的那一列有橘色圓點，
詳細內容會說明改了什麼。HTTPS 需要勾選「解密 HTTPS」，規則才看得到內容。

「流量」旁的**連線**像 Sniffnet 一樣，不經代理就列出作業系統所有開著的 TCP 與 UDP 連線：
每個程序（名稱與 PID）、本機與遠端位址、狀態，每 2 秒重新列出一次，可依程序、位址或狀態篩選，
監聽中的連線會淡化顯示。它讀的是作業系統自己的表（macOS 與 Linux 用 `lsof`，Windows 用 `netstat`
與 `tasklist`），而不是擷取封包——那需要安裝驅動程式（Npcap），所以沒有位元組數。
macOS 與 Linux 上只顯示你自己的程序，其他程序的連線需要 root 權限。

## 命令列

```
apitool-cli <folder|request> [options]   執行請求與其測試
apitool-cli docs [folder] [-o api.md]     產生 Markdown API 文件（預設輸出到 stdout）；
                                          -o api.yaml 或 api.json 則輸出 OpenAPI 3.1
apitool-cli mock [folder] [--port 3000]   在 localhost 啟動模擬伺服器
apitool-cli mcp [--window]                以 stdio 提供 MCP 伺服器
```

所有指令都接受 `--workspace <dir>`。請求名稱與樹狀清單中的相同（`users`、`users/get user`；`.`
代表整個集合）。

| 選項 | |
|---|---|
| `-e, --env <name>` | 使用的環境 |
| `-d, --data <file>` | CSV 或 JSON 資料檔；每一列跑一輪 |
| `-n, --iterations <n>` | 沒有資料檔時的執行輪數（預設 1） |
| `--files <dir>` | 允許請求上傳這個資料夾裡的檔案；可重複指定 |
| `--delay <ms>` | 請求之間的間隔 |
| `--bail` | 遇到第一個失敗的請求就停止 |
| `--junit <file>` | 另外輸出 JUnit XML 報告 |

沒有 `--files` 時，只會送出工作區 `files/` 資料夾裡的檔案，以及在視窗中已允許送到同一台主機的檔案；
請求若用到其他檔案就會失敗，並指出是哪一個。

結束碼：`0` 全部通過、`1` 有失敗、`2` 無法執行。

## MCP 伺服器

`apitool-cli mcp` 讓 LLM 用戶端在工作區中列出、讀取、寫入、移動、刪除、傳送與執行請求，編輯
資料夾與變數，匯入集合與規格，產生程式碼，讀取歷史紀錄，以及監聽串流（SSE、WebSocket、
Socket.IO、MQTT、gRPC）。標為唯讀的工具一律遮蔽機密值與 OAuth token，程式碼片段中也一樣；
要取得環境的機密值，用沒有標為唯讀的 `reveal_secrets`。上傳檔案、用 `.creds` 檔登入 NATS 的規則
與命令列相同，也可以加 `--files <dir>`。

「設定 > MCP」提供 Claude Code、Claude Desktop 或 Cursor 可直接複製的設定：

```json
{ "mcpServers": { "apitool": {
    "command": "C:\\Users\\you\\apitool\\apitool-cli.exe",
    "args": ["mcp", "--workspace", "C:\\Users\\you\\apitool\\workspace"] } } }
```

在 Windows 上，請像這裡一樣把 apitool 放在自己的使用者資料夾裡：工作區就在執行檔旁邊，放在
`C:\tools` 這類資料夾的話，電腦上每個帳號都讀得到。

視窗重新取得焦點時，GUI 會重新讀取工作區。

開啟「讓它操作這個視窗」後，視窗本身會提供 MCP 服務（每次啟動產生新的 token，拒絕來自網頁的
連線），`apitool-cli mcp --window` 則轉接到它。預設監聽 127.0.0.1，每次啟動挑一個新的空閒連接
埠，除非在設定中指定了主機與連接埠。直接用 HTTP 連線的用戶端，則送到設定中顯示的網址，並把同
樣顯示在那裡的 token（旁邊有複製圖示）放在 `Authorization: Bearer`，走 HTTP/1.1 或不加密的
HTTP/2（h2c，prior knowledge）皆可。此時用戶端還能看到目前開著什麼（未儲存的修改、回應、進行
中的串流），開啟請求、按下傳送、切換環境，所做的變更也會立即顯示。

## 工作區與資料

| | macOS 與 Linux | Windows |
|---|---|---|
| 工作區 | `$APITOOL_WORKSPACE`，未設定時為 `$XDG_DATA_HOME/apitool`（`~/.local/share/apitool`） | `$APITOOL_WORKSPACE`，未設定時為執行檔旁的 `workspace/` |
| 記錄檔 `apitool.log`、視窗狀態 `.window.ron` | `$XDG_STATE_HOME/apitool`（`~/.local/state/apitool`） | 工作區內 |

記錄檔保留 1 MB 以及前一份（`apitool.log.1`），每一行都標出寫下它的原始碼位置
（`src/http.rs:478`）。「設定 > 一般」可選擇記錄多少：預設為「一般」；「除錯」會加上請求與串流的
每個步驟（實際使用的代理伺服器或 PAC 結果、連線、TLS、重新導向、狀態碼與耗時），以及網路函式庫
自己的步驟；「追蹤」再加上每則訊息的大小與回應標頭的名稱。標頭的值、內文與權杖一律不寫入，URL
的查詢字串也會去掉。旁邊的資料夾圖示可開啟記錄檔所在的資料夾。

工作區把所有資料存在單一 SQLite 檔 `apitool.db`。集合、環境與全域變數另外以 TOML 寫在旁邊，
方便納入 git（`collections/`、`environments/`、`globals.toml`），雙向自動保持一致，不需要任何
操作。

機密值、歷史紀錄、Cookie 與 OAuth token 只存在資料庫中。機密值、Cookie 與 OAuth token 由作業系統
加密（Windows 用 DPAPI、macOS 用登入鑰匙圈中的金鑰；Linux 上不加密），因此資料庫複製給其他使用者
或其他電腦後無法解開，要在那裡重新登入。歷史紀錄與過去的回應沒有加密；過去的回應
裡有當時送出的標頭，包括 token 與 Cookie。你允許過哪些檔案送到哪台主機，這份清單也一樣加密，而且只有在這台電腦上加密的才算數。
Linux 不加密，所以別人給你的工作區若帶著清單，在 Linux 上會被當成你自己允許的。
macOS 與 Linux 上，其他帳號讀不到資料庫，也讀不到預設的工作區、記錄檔與快取資料夾；
自己指定的工作區資料夾則維持原有權限。

## 同步

「設定 > 同步」把工作區的檔案樹放進 GitHub.com 或 GitLab.com 的私有儲存庫，讓兩台電腦共用同一個
工作區。

1. 填入儲存庫（`owner/name` 或網址）、分支與 token；token 和機密值一樣加密保存。「建立 token」
   會開啟提供者的頁面，並預先填好所需設定：
   - GitHub：fine-grained token，對該儲存庫有 Contents 讀寫權限。
   - GitLab：`api` scope。
2. 按狀態列的 ↻，會拉下遠端的變更、推上本機的變更，合成一個 commit；連線走請求所設定的代理
   伺服器。設定「自動同步」後，apitool 啟動時也會同步一次，之後每 5、15、30 或 60 分鐘一次。

上次同步後兩邊都改過的請求，會詢問要保留儲存庫的版本還是這台電腦的版本。

| 資料 | 是否同步 |
|---|---|
| 集合、環境、全域變數 | 一律同步 |
| 機密值、歷史紀錄、Cookie、OAuth token | 只同步在「一併同步」中勾選的項目 |
| 過去的回應內容、介面狀態 | 不同步 |

勾選的項目會以密語加密（每台電腦使用相同密語；PBKDF2 與 AES-256-GCM），存進儲存庫的
`.apitool/`，絕不會寫進工作區資料夾；並逐筆合併：兩台電腦的傳送紀錄會累加，兩邊都改過的機密值
會詢問，兩邊都改過的 Cookie 與 token 則各自保留本機的版本。

儲存庫中的其他檔案不會被動到。

## 致謝

介面圖示來自 [Lucide](https://lucide.dev)（ISC 授權，見 `assets/icons/LICENSE`）。
內建的 JavaScript 函式庫（授權各附在 `vendor/`）：chai、crypto-js、lodash、moment、tweetnacl、@noble/ed25519、
sucrase（TypeScript）與 js-beautify（格式化）。

## 贊助

贊助完全自願，不會解鎖任何功能。除了 Ko-fi，也可以用 [USDT 或 BTC](https://linzeyan.github.io/zh-tw/support/)。

<a href="https://ko-fi.com/C7A32D2NFU"><img height="36" src="https://storage.ko-fi.com/cdn/kofi6.png?v=6" alt="Buy Me a Coffee at ko-fi.com"></a>
