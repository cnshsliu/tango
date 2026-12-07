# 自己的 harness 如何登录 Grok，并和 Grok CLI 共用 `~/.grok/auth.json`

新机器上不必先安装 Grok CLI。Harness 自己走公开的 PKCE 登录，把结果写成 `~/.grok/auth.json`。以后装上 Grok CLI（本文对照的是 1.0.104），它下次请求会读这个文件，并刷新同一条会话。

这是登录会话，不是 `XAI_API_KEY`。文件里已有会话时，Grok CLI 忽略环境变量里的 API key。

## 端点

发现文档：`https://auth.x.ai/.well-known/openid-configuration`

| 用途 | 地址 |
|---|---|
| 授权 | `https://auth.x.ai/oauth2/authorize` |
| 换 token | `https://auth.x.ai/oauth2/token` |
| 用户信息 | `https://auth.x.ai/oauth2/userinfo` |
| 模型 API | `https://api.x.ai/v1` |

Issuer 是 `https://auth.x.ai`。公开 client id 是 `b1a00492-073a-47ea-816f-4c329264a828`。Token 端点允许 `none`，没有 client secret。`authorize` 若返回 `invalid_client`，说明这个 client id 已经换过，要从一台装了当前 Grok CLI、且登录成功的机器上读 `oidc_client_id`。

请求的 scope：

```
openid profile email offline_access grok-cli:access api:access conversations:read conversations:write workspaces:read workspaces:write
```

其中 `offline_access` 用来拿 refresh token，`api:access` 用来调 `api.x.ai`。

## 登录

1. 在 `127.0.0.1` 上绑一个空闲端口。Redirect URI 是 `http://127.0.0.1:<port>/callback`。端口可以变，路径必须是 `/callback`。
2. 生成 PKCE verifier，以及它的 S256 challenge。
3. 打开浏览器，访问 `https://auth.x.ai/oauth2/authorize`，query 如下：

| 参数 | 值 |
|---|---|
| `response_type` | `code` |
| `client_id` | `b1a00492-073a-47ea-816f-4c329264a828` |
| `redirect_uri` | 上面的 loopback URI |
| `scope` | 上一节那一整串 |
| `code_challenge` | S256 challenge |
| `code_challenge_method` | `S256` |
| `state` | 随机值，回调时原样核对 |

4. 浏览器打到 `/callback` 后核对 `state`，再向 `https://auth.x.ai/oauth2/token` POST `application/x-www-form-urlencoded`：

```
grant_type=authorization_code
code=<code>
redirect_uri=<同一个 URI>
client_id=b1a00492-073a-47ea-816f-4c329264a828
code_verifier=<verifier>
```

5. 解码 access token 的 payload，不要把它写进日志。里面有 `sub`、`principal_type`、`principal_id`、`team_id`、`exp`。再 `GET https://auth.x.ai/oauth2/userinfo`，头是 `Authorization: Bearer <access_token>`，取出 `email` 和 `given_name`。

## 写入 `~/.grok/auth.json`

原子写入，文件权限 `0600`。对象的键必须正好是 `https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828`。

```json
{
  "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
    "key": "<access_token>",
    "refresh_token": "<refresh_token>",
    "auth_mode": "oidc",
    "create_time": "2026-12-05T18:00:00.000000Z",
    "expires_at": "<access token 的 exp，UTC，带微秒>",
    "user_id": "<sub>",
    "email": "<userinfo.email>",
    "first_name": "<userinfo.given_name>",
    "principal_type": "User",
    "principal_id": "<principal_id>",
    "team_id": "<team_id>",
    "oidc_issuer": "https://auth.x.ai",
    "oidc_client_id": "b1a00492-073a-47ea-816f-4c329264a828"
  }
}
```

`key` 就是 access token。调 `https://api.x.ai/v1` 时放在 `Authorization: Bearer`。

时间用 UTC，形如 `2026-12-05T18:00:00.000000Z`。`expires_at` 以 access token 的 `exp` 为准。

Grok CLI 还会另调一次 profile，补上 `profile_image_asset_id`、`coding_data_team`、`team_zero_data_retention`、`coding_data_retention_opt_out`。这几项不写也不影响共用这条会话。

Grok CLI 会热加载这个文件。外部程序写完后，已打开的 CLI 下一次请求就会用新凭证，不用重启。

## 刷新

`expires_at` 前大约五分钟：对 `~/.grok/auth.json.lock` 做独占 flock，重新读文件，再向同一个 token 端点 POST：

```
grant_type=refresh_token
refresh_token=<当前的 refresh_token>
client_id=b1a00492-073a-47ea-816f-4c329264a828
```

把新的 `key` 和新的 `refresh_token` 一起写回去。Refresh token 只能用一次。两个进程同时刷新会把会话作废。Harness 和 Grok CLI 同时存在时，必须共用这把锁。

## 不要用 API key 冒充这次登录

`~/.grok/auth.json` 里的会话和 `xai-...` API key 不是同一个凭证。Grok CLI 的选择顺序是：模型自己的 `api_key` / `env_key`，然后是这个会话，最后才是 `XAI_API_KEY`。

这个文件也不用于 Git。`grok login` 不会写入 Git 凭证。
