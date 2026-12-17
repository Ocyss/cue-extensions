# Douban / 豆瓣

Movie and TV metadata, ratings, episode details, public charts and optional read-only wishlist sync. Health checks probe a public chart, not the session or sync state.

## Desktop fallback / 桌面端回退

`enable_desktop_fallback` allows desktop JSON suggestions and summaries after Rexxar failures. Missing poster or identity evidence can also trigger one shared subject HTML request. The page must identify the requested subject through canonical or Open Graph URLs. Conflicting identities, login requirements, verification and rate limits stop fallback.

启用 `enable_desktop_fallback` 后，Rexxar 失败时可请求桌面端 JSON 联想或摘要。摘要不可用、信息不足或缺少海报、身份依据时，最多补取一次条目 HTML，并通过 canonical 或 Open Graph 地址核对条目。身份冲突、要求登录、安全验证或限流都会终止回退。

## Identity / 身份转换

Movie and TV: `douban → imdb` only. JSON detail and the verified page share poster and IMDb extraction. TV requires explicit series evidence; a TV flag alone is insufficient. Season and episode evidence blocks conversion. Use `cue.scraper.tmdb` for the next hop from IMDb.

仅支持豆瓣条目转 IMDb。详情与身份解析复用 JSON 和已核验的条目页，不从推荐区猜测 ID。电视条目必须有明确整剧依据，单凭 `tv` 不足以判断；存在季、集标记时不输出 IMDb。需要 TMDB 时可由推荐扩展 `cue.scraper.tmdb` 从 IMDb 继续转换。

Identity lookup reads only subject identity fields, not credits, artwork or episode details. It stops at a confirmed match. With `enable_desktop_fallback` enabled, unavailable Rexxar JSON can fall back to the desktop abstract. Missing evidence can then use the desktop page and finally `https://www.douban.com/doubanapp/h5/movie/{id}/desc`. Each source is read at most once per lookup. Full scraping reuses its existing JSON and page instead of running a second lookup.

H5 reads only IMDb-labelled table rows. Canonical/Open Graph URLs must identify the requested subject. The `/movie/` path alone does not prove media type. The extension never sends the configured Cookie to `www.douban.com`. Login, verification, throttling and conflicting evidence stop lookup. A clean miss returns no IDs; an unresolved network failure returns an error.

独立身份查询只读取条目身份字段，不映射演职员、图片或分集；确认匹配即停止。开启 `enable_desktop_fallback` 后，Rexxar JSON 不可用时可回退到桌面摘要，证据不足再依次检查桌面条目页和 H5 详情表格。每个来源每次查询最多请求一次，完整刮削复用已有 JSON 和 HTML，不另跑身份查询。

H5 仅提取 IMDb 标签行，核验 canonical / Open Graph 条目地址，不把路径中的 `movie` 当作电影证据。不会向 `www.douban.com` 发送配置的 Cookie。登录、验证、限流或身份冲突会终止查询。正常未匹配返回空列表；发生网络错误且最终未匹配时返回错误。

## Person identities / 人物身份

`douban` is the movie celebrity ID (P5284); `douban_personage` is the personage ID (P12836). Both support details, cross-lookup and IMDb. A celebrity response can identify a personage; its `id` is not the input celebrity ID. The extension checks `personage/{id}.celebrity_id` before returning both IDs. A personage without a celebrity mapping retains its own profile. Name-only credits can trigger one additional roster request per subject.

人物命名空间 `douban` 对应旧版电影人物（P5284），`douban_personage` 对应新版人物（P12836）。两者均支持详情、互查和 IMDb。旧接口返回的人物主体号须通过新版接口的 `celebrity_id` 核验；没有旧号的新版人物保留自身资料。演职员缺少身份信息时，每个条目最多额外请求一次演职员表，不按姓名或数字长度推断身份。

## Wishlist sync

Enable `wish_sync_enabled` and set `user_mappings` to one `cue_user_id=douban_uid` per line. A shared list is fetched once per run. Set `wish_sync_cron` to a five-field UTC schedule (`0 2 * * *` = daily at 02:00 UTC), or leave blank for manual runs only. Keep session cookies private.

Each run reads the newest `wish_sync_max_pages` pages (default 5, 20 entries per page). `baseline_only` records the first successful window without actions; `sync_existing` includes existing entries in that window. Older pages are not backfilled. Increasing the limit can expose unseen older entries as new.

`request_only` is the default. `follow_and_request` requests both kinds but follows only TV; `follow_only` skips movies. Successful actions are remembered per mapping, even after manual cancellation. Removing an entry never cancels anything. Failed actions retry while visible. Interrupted lists are discarded; login or rate limits stop the run. After the initial snapshot, only the affected subject is written to KV. An interruption or lost commit leaves only the in-flight action uncertain. It is reported as a state error and not replayed; other actions remain eligible.

## 想看同步

启用同步，在 `user_mappings` 中每行填写 `Cue 用户 ID=豆瓣 UID`。同一豆瓣列表每轮只抓取一次。`wish_sync_cron` 使用 UTC 五段 cron，例如 `0 2 * * *` 表示每天 UTC 02:00，留空仅手动执行。请妥善保管 Cookie。健康检查仅访问公开榜单，不验证登录状态或写入同步标记。

每轮读取最新若干页（默认 5 页，每页 20 条）。默认首次成功读完设定范围仅建立基线，也可选择同步范围内已有想看。不会继续补扫更早的页面；调高上限后，未见过的历史条目可能被当作新增。

默认仅请求。追更只适用于剧集，仅追更时跳过电影。每条映射分别记录成功动作，用户主动撤销后不重复执行，也不根据豆瓣列表变化推断取消。失败动作在条目仍可见时重试。分页异常时丢弃该列表，遇到登录或限流错误停止本轮。建立基线后仅写入相关条目的状态。执行中断或提交失败时，仅当前动作结果不明，报告状态错误且不自动重放；同一条目的其他动作和后续条目仍可执行。
