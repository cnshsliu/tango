# Tango 网关源使用说明（Tknet / TokenHub / Ruaara）

Tango 内置三个网关源。它们是**三个独立服务、三套独立密钥**；模型清单不写死在 Tango 里，
而是用你的密钥向各源的 `/models` 现拉（动态目录），再与内置推荐 presets 合并供你选择。

| 显示名 | 源 id | endpoint | key 环境变量 | 模型 id 前缀 |
| --- | --- | --- | --- | --- |
| Tknet | `tknet` | `https://tknet.ai/api/v1` | `TKNET_API_KEY` | `tknet/…` |
| TokenHub | `tkhub` | `https://hub.tknet.ai/v1` | `HUB_TKNET_API_KEY` | `tkhub/…` |
| Ruaara | `ruaara` | `https://hub.ruaara.com/v1` | `HUB_RUAARA_API_KEY` | `ruaara/…` |

> 源 id 曾叫 `hub-tknet` / `hub-ruaara`；旧 id 与旧配置仍可用（自动别名到 `tkhub` / `ruaara`）。

## 1. 配置密钥

把密钥写进 `~/.tango/env`（每行 `KEY=VALUE`，文件权限 600），或项目目录下的 `.env`（优先级最高），或自行 export：

```
TKNET_API_KEY=…
HUB_TKNET_API_KEY=sk-tg-…
HUB_RUAARA_API_KEY=sk-tg-…
KIMI_CODE_API_KEY=sk-kimi-…
```

- env 文件在每次解析密钥时重读，改完不必重启；但动态目录有 10 分钟缓存，想立刻看到新源可重开
  `/model`（缓存过期后）或 `/restart`。
- 两个 hub 的密钥格式为 `sk-tg-` 前缀；Tknet 的密钥格式以其网关为准，**三者不通用**。
- 没配密钥的源不会报错：`/model` 里该分组显示一行「需设置 <变量名>」提示。
- 完全没有密钥时，tango 会列出三个源的注册地址、变量名和两种设置方式（系统环境变量 `export …`，或写进 `~/.tango/env`）。
- 只配了 hub 密钥的新安装也能启动：启动时若离线列表里没有可用模型，会先拉一次该源的 `/models` 再选模型；`tango --models` 同样会先拉取。
- 启动提示：找到 `HUB_RUAARA_API_KEY` / `HUB_TKNET_API_KEY` / `KIMI_CODE_API_KEY` 时，TUI 启动页（以及 one-shot 的 stderr）
  会提示一行「Found env … — will load models from hub.ruaara.com / hub.tknet.ai / api.kimi.com automatically」
  （中文界面为「检测到环境变量 … — 将自动从 … 加载模型」），说明这些目录会被自动拉取。
- **Kimi Code** 不是上述三源之一：设置 `KIMI_CODE_API_KEY` 后，tango 向
  `https://api.kimi.com/coding/v1/models` 拉清单，模型 id 为 `kimi-code/…`。该接口自带
  上下文、视觉、推理和 effort；输出上限记为 32768。拉到的行同样整行替换 `models.json` 里同 id 的条目。
- 内置静态预设只有 Tknet 的三条 Claude 线；其他供应商不再内置，需要的话自己在 `models.json` 里添加。

## 2. 查看与选择模型

-  shell：`tango --models` 按源分组列出（Tknet / TokenHub / Ruaara / 其余平台）。
-  TUI：`/model` 或点击输入框下方 footer 的模型按钮，打开选择框：
   -  **分组标题 = 显示名**（Tknet / TokenHub / Ruaara）；
   -  每行 = 模型 id（如 `tkhub/claude-opus-5-5`），右侧为上下文窗口；
   -  **非对话模型不列出**：`/models` 不带类型字段，只能按名字判断——id 里含
      `image`、`imagine`、`seedream`、`dall-e`、`flux`、`sdxl`、`stable-diffusion`、`sora`、`veo`、
      `kling`、`tts`、`whisper`、`speech`、`audio`、`embed`、`rerank`、`moderation`、`transcribe`、`video`
      （不分大小写）的视为图片 / 语音 / 向量 / 视频模型，不进 `/model` 和 `tango --models`
      （如 TokenHub 的 `seedream-5-5`、`grok-imagine-image`、`gpt-image-2.6-*`）。
      `models.json` 里自己写的条目不受影响。
   -  **同名模型只显示一行**：Tknet 的 `/models` 同一个 id 会按渠道出现多次（50 条、16 个 id），
      `/model` 和 `tango --models` 里每个 id 只列一行。
   -  **可以覆盖**（`~/.tango/config.json`）：
      ```json
      { "gatewayShown": ["gpt-image-2.6-flare"], "gatewayHidden": ["claude-haiku"] }
      ```
      两项都是「不分大小写的子串或完整模型名」（不带 `tkhub/` 前缀）。`gatewayShown` 把被内置规则
      藏掉的模型放回来，优先级最高；`gatewayHidden` 在内置规则之外再藏一批。被藏掉的模型不能靠
      `/model <完整 id>` 选中（选择器里没有它）；要日常使用，就加进 `gatewayShown`，或在 `models.json` 里写一条。
   -  打字模糊过滤、↑↓/滚轮/数字选择、回车切换；`←`/`→` 调推理力度并随回车一起生效。
- 直接切换：`/model <id>`（如 `/model tkhub/claude-opus-5-5`），支持模糊匹配与旧 id 别名；
  加 `--session`/`-s` 只改本会话、不写全局默认。
- 默认模型：config 的 `model`，否则第一个有密钥的内置 preset（`tknet/claude-sonnet-5-5`）。

## 3. 动态目录与内置 presets 的分工

- 打开 `/model` 时，对每个**有密钥**的源请求 `/models`，结果缓存 10 分钟（cache-first）。
  拉取失败保留上一次好的清单；断网时仍可用缓存与内置表。
- 内置 presets（Tknet 的三条 Claude 线等）是**离线、核对过价格**的推荐层，也是默认模型来源。
- 动态条目没有列表价：成本显示 0；上下文默认 128k（接口给了就用接口的）。
  与内置同 id 的模型保留内置核对过的价格与上下文；`models.json` 里同一 id 的条目会被动态目录整行替换（见 §4）。
- 实际账单以各网关为准；Tknet 按列表价计费（定价组折扣 Tango 看不到）。

## 4. 覆盖与新增（models.json）

`~/.tango/models.json` 与内置同 id 的条目会覆盖价格/上下文等字段；新 id 则新增。
但有一个替换规则：某个有密钥的网关源（Tknet / TokenHub / Ruaara）拉到 `/models` 之后，
动态目录里同 id 的行会**整行替换** `models.json` 的那条（key 自己列出的答案优先；你在
那一行写的 baseUrl、apiKey、价格等都不参与，也不会回填它）；拉到的清单里没有的 id 才保留
你的条目。唯一例外是显式 `billing` 策略（`free` / `quota` / `metered`），它会按 id 写回动态行；
`billing: null` 和不写该字段都不构成策略，内置 preset 的 billing 也不会冒充用户设置。
`models.json` 文件本身不会被改动。例子：

```json
[
  {
    "id": "tkhub/claude-opus-5-5",
    "provider": "tkhub",
    "model": "claude-opus-5-5",
    "api": "openai-completions",
    "baseUrl": "https://hub.tknet.ai/v1",
    "apiKey": "HUB_TKNET_API_KEY",
    "contextWindow": 200000,
    "cost": { "input": 3, "output": 15 },
      "billing": "quota"
  }
]
```

`billing` 缺省为 `metered`，非法值会指出具体模型并报错。`free` 与 `quota` 的边际成本均为零，
即使有旧价格表也不会计费；额度模型明确报额度耗尽时，本轮改走后备模型，下一轮优先再试。
普通 429 仍按原重试策略处理。

## 5. 常见问题

- **分组里看不到某个源**：先确认密钥已设；再确认 TUI 客户端是新镜像——旧客户端的 `/restart`
  只重拉 serve，不换 TUI 自身；**退出 TUI 重开**才会加载新界面（分组标题、缺 key 提示行）。
- **401 / invalid API key**：密钥与源不匹配（三者独立），或前缀不对（hub 为 `sk-tg-`）。
- **模型列表过期**：动态目录缓存 10 分钟；`/restart` 或等缓存过期即刷新。
- **高级/测试**：`TANGO_GATEWAYS_JSON` 可用一个 `[{id,label,baseUrl,keyEnv}]` 数组替换内置三源
  （私有网关或测试用）。网关动态目录和内置模型表是分开的，没有远程模型文件可关。
