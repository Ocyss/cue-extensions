# Cue WASM 扩展

从 Cue 主仓库根目录执行。`extensions/Cargo.toml` 同时包含 `crates/` 下的正式扩展和 `examples/` 下的示例。

```sh
# 默认只构建正式扩展，输出到 extensions/dist/
mise run //ext:build
# 同时构建示例
mise run //ext:build --examples
# 指定输出目录
mise run //ext:build --out "path/to/output"
```

默认构建跳过示例，不会清理输出目录中已有的示例文件。`mise run install:extensions` 直接将正式扩展构建到 `CUE_DATA_DIR` 下的 `extensions/`，`mise run dev` 在启动服务端前执行该安装任务。仅运行 `mise run //s:dev` 不会重新安装扩展。

## 图标资源

- https://dashboardicons.com/icons
- https://icones.js.org
- https://www.iconfont.cn
