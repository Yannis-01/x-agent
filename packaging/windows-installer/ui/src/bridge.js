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
          build_label_zh: "v2.4.0 · Windows 64 位原生构建",
          build_label_en: "v2.4.0 · Windows 64-bit native build",
          tagline_zh: "面向开发者的本地智能编程助手，原生 Rust CLI & TUI，轻量高效、本地优先。",
          tagline_en: "Local-first AI coding assistant for developers, built as a fast native Rust CLI & TUI.",
          license_title_zh: "CodeAgent 软件许可协议",
          license_title_en: "CodeAgent Software License Agreement",
          license_sections: [
            {
              title_zh: "1. 本地运行与数据隐私：",
              title_en: "1. Local execution and data privacy. ",
              body_zh: "CodeAgent 默认在您的本地设备运行命令行内核 (CLI)、终端界面 (TUI) 与工具链，未经您的明确配置，不会将本地源代码上传至任何第三方服务器。",
              body_en: "By default, CodeAgent runs its CLI engine, interactive TUI, and toolchain locally on your device. It does not upload local source code to third-party servers unless you explicitly configure it to do so.",
            },
          ],
          core_size_mb: 42.8,
          runtime_badge_label: "CLI + TUI",
          ecosystem_badge_zh: "MCP / Skills",
          ecosystem_badge_en: "MCP / Skills",
        },
        is_elevated: false,
        default_user_install_dir: "D:\\CodeAgentCLI",
        default_user_data_dir: "C:\\Users\\Developer\\.cac",
        default_all_users_install_dir: "C:\\Program Files\\CodeAgentCLI",
        default_all_users_data_dir: "C:\\Users\\Developer\\.cac",
        components: [
          {
            id: "core",
            name_zh: "CodeAgent 核心程序",
            name_en: "CodeAgent Core",
            desc_zh: "包含 codeagent 命令行内核、交互式终端界面 (TUI) 与本地运行时",
            desc_en: "Core CLI engine (codeagent), interactive TUI, and local runtime",
            size_mb: 42.8,
            required: true,
            default_selected: true,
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
        { key: "disk", label_zh: "磁盘可用空间", label_en: "Available disk space", detail_zh: "可用 148.6 GB（最低要求 512 MB）", detail_en: "148.6 GB free (512 MB required)", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: true },
        { key: "memory", label_zh: "系统内存", label_en: "System memory", detail_zh: "物理内存 32.0 GB（可用 18.4 GB · 要求 4 GB）", detail_en: "32.0 GB RAM (18.4 GB free · 4 GB required)", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: false },
        { key: "terminal", label_zh: "终端环境", label_en: "Terminal environment", detail_zh: "已检测到 Windows Terminal (wt.exe)，可获得最佳 TUI 显示体验", detail_en: "Windows Terminal (wt.exe) detected for optimal TUI rendering", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: false },
        { key: "running_process", label_zh: "运行冲突检查", label_en: "Process conflict check", detail_zh: "未检测到正在运行的 codeagent / codeagent-tui 进程", detail_en: "No running codeagent or codeagent-tui processes detected", badge_zh: "已通过", badge_en: "Passed", status: "pass", required: false },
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

// Windows "Make text bigger" (Settings > Accessibility > Text size) is folded into WebView2's
// rasterization scale, so the fixed 920x600 CSS layout needs more physical pixels than the
// DPI-sized native window provides and gets clipped. Grow the window by the text scale factor
// (clamped to the monitor work area) and zoom the layout down to whatever viewport remains.
(function (global) {
  var DESIGN_WIDTH = 920;
  var DESIGN_HEIGHT = 600;
  var MIN_SCALE = 0.3;
  var WORK_AREA_FILL = 0.96;
  var growAttempted = false;

  function computeFitScale(viewWidth, viewHeight) {
    if (!(viewWidth > 0) || !(viewHeight > 0)) {
      return 1;
    }
    var scale = Math.min(viewWidth / DESIGN_WIDTH, viewHeight / DESIGN_HEIGHT, 1);
    if (scale >= 0.995) {
      return 1;
    }
    return Math.max(scale, MIN_SCALE);
  }

  function applyFitScale() {
    var doc = global.document;
    if (!doc || !doc.body) {
      return 1;
    }
    var scale = computeFitScale(global.innerWidth, global.innerHeight);
    var zoom = scale === 1 ? "" : String(scale);
    var targets = doc.querySelectorAll(".installer-window, #licenseModal > div");
    for (var i = 0; i < targets.length; i += 1) {
      targets[i].style.zoom = zoom;
    }
    var body = doc.body.style;
    body.display = scale === 1 ? "" : "flex";
    body.alignItems = scale === 1 ? "" : "center";
    body.justifyContent = scale === 1 ? "" : "center";
    return scale;
  }

  function tauriWindowApi() {
    var tauri = global.__TAURI__;
    if (tauri && tauri.window && typeof tauri.window.getCurrentWindow === "function") {
      return tauri.window;
    }
    return null;
  }

  async function growWindowForTextScale() {
    var api = tauriWindowApi();
    if (!api || growAttempted) {
      return;
    }
    if (global.innerWidth >= DESIGN_WIDTH - 1 && global.innerHeight >= DESIGN_HEIGHT - 1) {
      return;
    }
    growAttempted = true;
    var dpr = global.devicePixelRatio || 1;
    var wantWidth = DESIGN_WIDTH * dpr;
    var wantHeight = DESIGN_HEIGHT * dpr;
    var ratio = 1;
    var monitor = typeof api.currentMonitor === "function" ? await api.currentMonitor() : null;
    var area = monitor && ((monitor.workArea && monitor.workArea.size) || monitor.size);
    if (area && area.width > 0 && area.height > 0) {
      ratio = Math.min(
        1,
        (area.width * WORK_AREA_FILL) / wantWidth,
        (area.height * WORK_AREA_FILL) / wantHeight
      );
    }
    var win = api.getCurrentWindow();
    await win.setSize(
      new api.PhysicalSize(Math.round(wantWidth * ratio), Math.round(wantHeight * ratio))
    );
    await win.center();
  }

  function start() {
    applyFitScale();
    growWindowForTextScale()
      .catch(function (err) {
        console.warn("Installer window auto-resize failed:", err);
      })
      .then(applyFitScale);
  }

  global.addEventListener("resize", applyFitScale);
  if (global.document.readyState === "loading") {
    global.document.addEventListener("DOMContentLoaded", start);
  } else {
    start();
  }

  global.InstallerViewportFit = {
    computeFitScale: computeFitScale,
    applyFitScale: applyFitScale,
  };
})(window);
