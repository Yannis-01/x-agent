## Purpose

规定 `session.media.list` 与 `session.media.get` 两个 v2 HTTP 端点的路径、参数与响应。

## ADDED Requirements

### Requirement: Media list endpoint

`GET /api/v2/session/{sessionID}/media` SHALL 返回当前会话的媒体元信息列表；查询参数 SHALL 支持 `type`、`subtype` 与正数 `limit`。非法的 `type` 或非正数 `limit` SHALL 返回 400。

#### Scenario: List media
- **WHEN** 会话中有一条 `image`/`png` 媒体，请求该端点
- **THEN** 返回 200，`items` 包含该媒体的 `path`、`type`、`subtype`、`size_bytes` 与时间

#### Scenario: Invalid filter
- **WHEN** 请求带 `?type=unknown`
- **THEN** 返回 400

### Requirement: Media get endpoint

`GET /api/v2/session/{sessionID}/media/{type}/{mediaID}` SHALL 返回单条媒体元信息；不存在的媒体 SHALL 返回 404，非法路径参数 SHALL 返回 400。

#### Scenario: Get media
- **WHEN** 请求已存在的 `image`/`png-<uuid>`
- **THEN** 返回 200，响应中的 `path` 与写入时返回的 URI 一致

#### Scenario: Missing media
- **WHEN** 请求不存在的媒体
- **THEN** 返回 404
