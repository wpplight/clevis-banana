# 香蕉素材（极简马克笔轮廓 + 浅黄水彩）

- `banana.svg`：可缩放矢量源文件，`viewBox="0 0 1024 1024"`，透明背景。
- `banana.png`：由 Inkscape 从 `banana.svg` 实际导出的 1024×1024 透明 PNG 预览。
- `banana-512.png`：由 `banana.png` 等比缩小到 512×512 的无损同色副本（仅缩放，不重画、不改配色），用于 clevis-ui 96 KiB 内联 PNG 上限（61757 字节）；SVG 仍为矢量源文件，窗口内香蕉入口直接内联 `banana.svg`。

## 造型与风格

- 单个香蕉本体，不拟人；月牙果身、很短的小果柄，果尖与果身同色。
- 一条干净的深棕粗轮廓，加一条弱化的浅金黄果棱线，没有果柄切面、深色果尖或额外高光。
- 内部只用单层浅黄水彩笔触与一点同色系稍深黄叠出轻微晕染和边缘留白；不含渐变或嵌入位图。

## 配色

- 轮廓：`#4A2B13`
- 底色：`#FFFDF3`
- 浅黄水洗：`#FFE463`
- 柔和深黄：`#FFD452`
- 弱化果棱线：`#DDAE3F`（低透明度）

## 重新导出 PNG

```bash
inkscape assets/banana/banana.svg \
  --export-type=png \
  --export-filename=assets/banana/banana.png \
  --export-width=1024 \
  --export-background-opacity=0
```
