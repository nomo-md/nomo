# Nomo 项目协作约定

跨模块或职责不清时查 [代码职责索引](CLASSMAP.md)，以当前源码为准。`docs/archive/` 仅供历史参考。

## 项目边界

- 保持 Rust / GPUI 原生实现，不恢复前端构建、Tauri 或 WebView 兜底。区分正式 Workspace 与 NomoMark 开发入口，未经要求不合并编辑模型。
- 根 workspace 只有 `src-gpui`，统一使用根 `Cargo.lock` 和 `target`。产品版本只在根 `Cargo.toml` 定义，发布二进制为 `nomo`。
- 输入、选区和滚动优先增量更新，避免逐次全文解析、序列化、全量渲染或反复同步测量布局。保持阅读位置和既有交互。
- 文档状态与视图绑定分离，缓存不能持有旧视图或回调。订阅、任务、动画和定时器须能释放，异步工作可取消或让过期结果失效。
- 隐藏和屏幕外内容按需加载。后台标签暂停非必要渲染，保留保存、恢复、外部同步和导出能力。
- 评估新增常驻实例、正文副本、依赖和渲染成本。缓存明确容量、字节预算、淘汰与清理时机，禁止裁剪撤销历史来节省内存。

## 验证与交付

- 仅改文档时检查内容和差异。普通代码运行 `cargo check --locked --bin nomo`，性能、实机或发布构建用 `cargo build --locked --release --bin nomo`。
- NomoMark 开发入口加 `--features nomo-mark-demo`。定向测试用 `cargo test --locked --release --features nomo-mark-demo --bin nomo <过滤条件>`，确认实际命中目标用例。
- 编辑、保存、恢复和撤销改动优先验证原始场景。生命周期和性能变更按[桌面测试与性能对照](docs/desktop-automation.md)选择相关检查。
- 真实桌面验收须获授权。模拟用户写作遵循[逐键测试方法](docs/manual-writing-test-method.md)。编译通过不能代替实机验证。
- [打包](docs/native-build.md)使用 `scripts/` 下的脚本，产物写入 `.artifacts/`。发布前核对[发行契约](docs/native-build.md#发行契约)。禁止发布 `automation` 测试构建。未经明确授权不安装应用、不创建发布标签、不发布。
- 仅在用户明确要求使用或维护 AOCI 时获取 `aoci_rules` 并遵循当前 Guide。工具不可用或索引不完整时说明限制，不猜写条目，继续可独立完成的工作。
