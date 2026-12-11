# Harnix Probe（Track 0 对照探针）

这是给 M-1a Track 0 用的最小 VS Code 扩展，不是产品代码。它只做五件事并记录结果，回答一个问题：扩展 API 通过 Remote-SSH 能观察和驱动远程工作区到什么程度。

五件事：读远程文件、写远程文件（写后读回核对）、向集成终端发命令、调用 VS Code 命令（格式化或 saveAll）、订阅诊断和保存事件并计数。

## 怎么跑

方式一（开发宿主，不打包）：

```sh
code --extensionDevelopmentPath="$PWD/experiments/track0/probe-extension"
```

打开的 VS Code 窗口里连上远程测试主机、打开远程工作区目录，再从命令面板运行 `Harnix Probe: Run All Checks`。结果同时打到输出面板的 `Harnix Probe` 频道，并写到工作区根目录的 `.harnix-probe-result.json`。

方式二（打包成 .vsix 再安装）：见 `docs/spikes/track0-report.md` 里准备阶段的记录。生成的 .vsix 在本机 `/tmp`，不入仓，安装命令 `code --install-extension <vsix文件>`。

注意：终端命令那一步只能把命令发进终端，API 读不回输出，这是探针要记录的结论之一，不是代码写错了。
