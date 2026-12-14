(function (global) {
  function hasTauriRuntime() {
    return Boolean(global.__TAURI__ && global.__TAURI__.core && global.__TAURI__.core.invoke);
  }

  function tauriInvoke(cmd, args) {
    return global.__TAURI__.core.invoke(cmd, args);
  }

  global.InstallerBridge = {
    get isTauri() {
      return hasTauriRuntime();
    },

    async getBootstrapInfo() {
      if (hasTauriRuntime()) {
        return await tauriInvoke("get_bootstrap_info");
      }
      return {
        mode: "install",
        branding: {
          app_name: "CodeAgent",
          product_id: "CodeAgent",
          version: "2.4.0",
          build_label_zh: "v2.4.0 正式版 · 64 位原生构建",
          build_label_en: "v2.4.0 release · 64-bit native build",
          tagline_zh: "面向开发者的本地智能编程助手，原生轻量、按需扩展、数据本地优先。",
          tagline_en: "A lightweight coding assistant for developers, with optional extensions and a local-first approach.",
          license_title_zh: "CodeAgent 软件许可协议",
          license_title_en: "CodeAgent Software License Agreement",
          license_sections: [
            {
              title_zh: "1. 本地优先与数据隐私：",
              title_en: "1. Local processing and data privacy. ",
              body_zh: "CodeAgent 默认在您的本地设备运行代码索引、MCP 协议桥接与隔离沙箱，未经您的明确配置，不会将本地源代码上传至任何第三方服务器。",
              body_en: "By default, CodeAgent runs code indexing, MCP bridging and sandboxed execution on your device.",
            },
          ],
          core_size_mb: 42.8,
          runtime_badge_label: "WebView2",
          ecosystem_badge_zh: "MCP 协议",
          ecosystem_badge_en: "MCP",
        },
        is_elevated: false,
        default_user_install_dir: "C:\\Users\\Developer\\AppData\\Local\\Programs\\CodeAgent",
        default_user_data_dir: "C:\\Users\\Developer\\AppData\\Local\\CodeAgent\\Data",
        default_all_users_install_dir: "C:\\Program Files\\CodeAgent",
        default_all_users_data_dir: "C:\\ProgramData\\CodeAgent\\Data",
        components: [
          {
            id: "core",
            name_zh: "MCP 协议桥接",
            name_en: "MCP Bridge",
            desc_zh: "主程序核心与本地 Model Context Protocol 协议桥接",
            desc_en: "Core application and local Model Context Protocol bridge",
            size_mb: 42.8,
            required: true,
            default_selected: true,
          },
          {
            id: "browser",
            name_zh: "浏览器自动化",
            name_en: "Browser Automation",
            desc_zh: "集成无头 Chromium 驱动，支持网页抓取、DOM 调试与端到端测试",
            desc_en: "Headless Chromium for web scraping, DOM debugging and end-to-end tests",
            size_mb: 86.4,
            required: false,
            default_selected: true,
          },
          {
            id: "semantic",
            name_zh: "语义索引",
            name_en: "Semantic Indexing",
            desc_zh: "本地向量检索引擎，为大型代码库提供毫秒级跨文件语义定位",
            desc_en: "Local vector search for millisecond-scale lookup across large codebases",
            size_mb: 45.8,
            required: false,
            default_selected: true,
          },
          {
            id: "sandbox",
            name_zh: "隔离执行",
            name_en: "Sandboxed Execution",
            desc_zh: "用 WinRestrictedSandbox 运行 Agent 生成的 Shell 命令，Bash 命令只能在这种沙箱里运行",
            desc_en: "Runs agent shell commands in WinRestrictedSandbox; Bash commands can only run in it",
            size_mb: 24.0,
            required: false,
            default_selected: true,
          },
          {
            id: "docparse",
            name_zh: "文档解析",
            name_en: "Document Parsing",
            desc_zh: "内置 PDF、Markdown 与 Office 文档离线结构化提取能力",
            desc_en: "Extract structured content from PDF, Markdown and Office files offline",
            size_mb: 28.5,
            required: false,
            default_selected: false,
          },
        ],
        initial_install_dir: null,
        initial_data_dir: null,
        auto_resume_options: null,
        previous_install: null,
        uninstall_info: null,
      };
    },

    async runEnvChecks(installDir) {
      if (hasTauriRuntime()) {
        return await tauriInvoke("run_env_checks", { installDir });
      }
      return [
        { key: "os", label_zh: "操作系统", label_en: "Operating system", detail_zh: "Windows 11 专业版 (Preview)", detail_en: "Windows 11 Pro (Preview)", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: true },
        { key: "webview2", label_zh: "WebView2 运行时", label_en: "WebView2 Runtime", detail_zh: "WebView2 Evergreen", detail_en: "WebView2 Evergreen", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: true },
        { key: "disk", label_zh: "磁盘可用空间", label_en: "Available disk space", detail_zh: "可用 148.6 GB（最低要求 512 MB）", detail_en: "148.6 GB free (512 MB required)", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: true },
        { key: "gpu", label_zh: "硬件加速", label_en: "Hardware acceleration", detail_zh: "Direct3D 12", detail_en: "Direct3D 12", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: false },
      ];
    },

    async inspectDiskSpace(path) {
      if (hasTauriRuntime()) {
        return await tauriInvoke("inspect_disk_space", { path });
      }
      return { path, drive: "C:", free_bytes: 159500000000, free_gb: 148.6, valid: true, writable: true, requires_elevation: false };
    },

    async pickFolder(initialPath) {
      if (hasTauriRuntime()) {
        return await tauriInvoke("pick_folder", { initialPath: initialPath || null });
      }
      return null;
    },

    async startInstall(options, onProgress) {
      if (hasTauriRuntime()) {
        const channel = new global.__TAURI__.core.Channel();
        channel.onmessage = (event) => {
          onProgress(event);
        };
        return await tauriInvoke("start_install", { options, onProgress: channel });
      }
      // Browser preview simulation
      for (const pct of [15, 45, 78, 100]) {
        await new Promise((r) => setTimeout(r, 250));
        onProgress({
          percent: pct,
          stage_zh: pct === 100 ? "安装已完成，即将进入结果页..." : "正在写入本地文件...",
          stage_en: pct === 100 ? "Installation complete..." : "Writing local files...",
          time: new Date().toTimeString().slice(0, 8),
          log_zh: `预览模式进度 ${pct}%`,
          log_en: `Preview progress ${pct}%`,
          level: "info",
        });
      }
      return { install_dir: options.install_dir, components: ["core", ...options.selected_components] };
    },

    async requestElevation(options) {
      if (hasTauriRuntime()) {
        return await tauriInvoke("request_elevation", { options });
      }
      throw new Error("Elevation only available in native Tauri runtime");
    },

    async startUninstall(installDir, removeDataDir, onProgress) {
      if (hasTauriRuntime()) {
        const channel = new global.__TAURI__.core.Channel();
        channel.onmessage = (event) => {
          onProgress(event);
        };
        return await tauriInvoke("start_uninstall", {
          installDir,
          removeDataDir: Boolean(removeDataDir),
          onProgress: channel,
        });
      }
      for (const pct of [15, 52, 76, 100]) {
        await new Promise((r) => setTimeout(r, 200));
        onProgress({
          percent: pct,
          stage_zh: pct === 100 ? "卸载已完成" : "正在清理程序文件...",
          stage_en: pct === 100 ? "Uninstallation complete" : "Removing application files...",
          time: new Date().toTimeString().slice(0, 8),
          log_zh: `预览卸载进度 ${pct}%`,
          log_en: `Preview uninstall progress ${pct}%`,
          level: "info",
        });
      }
    },

    async requestUninstallElevation(installDir, removeDataDir) {
      if (hasTauriRuntime()) {
        return await tauriInvoke("request_uninstall_elevation", {
          installDir,
          removeDataDir: Boolean(removeDataDir),
        });
      }
      throw new Error("Elevation only available in native Tauri runtime");
    },

    async launchApp(installDir, dataDir) {
      if (hasTauriRuntime()) {
        return await tauriInvoke("launch_installed_app", {
          installDir,
          dataDir: dataDir || null,
        });
      }
    },

    async minimizeWindow() {
      if (hasTauriRuntime()) {
        return await tauriInvoke("minimize_window");
      }
    },

    async closeWindow() {
      if (hasTauriRuntime()) {
        return await tauriInvoke("close_window");
      }
    },
  };
})(window);
