# Orbit Browser vs Ego-Lite 视频对比录制套件

本目录提供 **Orbit Browser** 与 **Ego-Lite** 在 **Antigravity + `hygo`** 驱动下完成 6 项真实网页任务的标准化预检、窗口对齐、录屏辅助与成片合成工具。

---

## 快速开始

### 1. 环境预检

检查 `ffmpeg`、浏览器应用、CLI 工具以及 6 个测试目标站点的网络连通性：

```bash
python3 scripts/video_compare/preflight.py
```

### 2. 窗口对齐

先查看当前可用的窗口与屏幕信息，再分别将 Orbit Browser 与 Ego-Lite 对齐到统一尺寸：

```bash
python3 scripts/video_compare/window_prep.py --list
python3 scripts/video_compare/window_prep.py --browser orbit --layout single
python3 scripts/video_compare/window_prep.py --browser egolite --layout single
```

### 3. 逐题录制

参考 [prompts.md](file:///Users/ashyh666/.gemini/antigravity/scratch/orbit/scripts/video_compare/prompts.md) 复制对应题目的提示词，在启动录屏后立刻发送给 Antigravity（`hygo` 模型）：

```bash
# 示例：录制 T1 的 Orbit Browser 版本
python3 scripts/video_compare/record_helper.py --task T1 --browser orbit

# 示例：录制 T1 的 Ego-Lite 版本
python3 scripts/video_compare/record_helper.py --task T1 --browser egolite
```

按同样方式依次完成 `T1` 至 `T6`（其中 `T6` 请按 [prompts.md](file:///Users/ashyh666/.gemini/antigravity/scratch/orbit/scripts/video_compare/prompts.md) 中的分镜脚本执行中途人工接管与交还）。

### 4. 合成单题与全片

录制完成后，使用合成脚本生成带标题栏、底部亮点字幕与双屏对比布局的视频：

```bash
# 自检合成管线（无需真实素材即可快速验证渲染与字幕）
python3 scripts/video_compare/compose_video.py --self-test

# 合成单题对比视频（如 T1）
python3 scripts/video_compare/compose_video.py --task T1

# 合成全部 6 题并拼接完整对比成片
python3 scripts/video_compare/compose_video.py --all
```

---

## 输出目录说明

所有原始录屏片段、临时合成文件与最终导出成片均统一写入：

- `target/video_compare/`（已纳入 `.gitignore`，不会污染仓库提交记录）

---

## 文件清单

- [tasks.json](file:///Users/ashyh666/.gemini/antigravity/scratch/orbit/scripts/video_compare/tasks.json)：6 道主任务与 2 道备选替换任务的元数据与验收标准
- [prompts.md](file:///Users/ashyh666/.gemini/antigravity/scratch/orbit/scripts/video_compare/prompts.md)：Antigravity + `hygo` 配置说明、公平性检查清单、T1–T6 一键复制提示词与 T6 人工接管分镜脚本
- `preflight.py` / `window_prep.py` / `record_helper.py` / `compose_video.py`：预检、窗口对齐、录制与成片合成脚本
