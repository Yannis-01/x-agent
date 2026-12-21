(function () {
  const I18n = window.CodeAgentI18n;
  const Bridge = window.InstallerBridge;

  const STEPS_META = [
    { id: 1, title: "简介与欢迎" },
    { id: 2, title: "环境检测" },
    { id: 3, title: "安装选项" },
    { id: 4, title: "安装位置" },
    { id: 5, title: "组件选择" },
    { id: 6, title: "安装进度" },
    { id: 7, title: "安装完成" },
  ];

  const UNINSTALL_STEPS_META = [
    { id: 1, title: "确认卸载" },
    { id: 2, title: "卸载进度" },
    { id: 3, title: "卸载完成" },
  ];

  const state = {
    mode: "install",
    step: 1,
    bootstrap: null,
    uninstallInfo: null,
    removeDataDir: false,
    uninstalling: false,
    uninstallDone: false,
    uninstallError: null,
    licenseAgreed: true,
    envChecking: false,
    envItems: [],
    envCheckedDir: "",
    installDir: "",
    dataDir: "",
    customInstallDir: false,
    customDataDir: false,
    pickingFolder: false,
    previousInstall: null,
    isUpgrade: false,
    diskInfo: null,
    selectedComponents: {},
    installScope: "current_user",
    options: {
      desktopShortcut: true,
      addToPath: true,
    },
    installing: false,
    elevating: false,
    installProgress: 0,
    installStageZh: "正在初始化安装事务...",
    installStageEn: "Starting installation...",
    installLogs: [],
    installDone: false,
    installError: null,
    receipt: null,
    darkMode: false,
  };

  function t(key, vars) {
    return I18n.t(key, vars);
  }

  function isZh() {
    return I18n.lang !== "en";
  }

  function pickText(zh, en) {
    return isZh() ? zh : en;
  }

  function applyTheme(dark) {
    state.darkMode = dark;
    document.documentElement.classList.toggle("dark", dark);
  }

  let toastTimer = null;
  function showToast(msg, vars) {
    const box = document.getElementById("toastBox");
    const text = document.getElementById("toastText");
    if (!box || !text) return;
    text.textContent = t(msg, vars);
    box.classList.remove("opacity-0", "translate-y-2");
    box.classList.add("opacity-100", "translate-y-0");
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      box.classList.remove("opacity-100", "translate-y-0");
      box.classList.add("opacity-0", "translate-y-2");
    }, 2600);
  }

  function getComponents() {
    return state.bootstrap?.components || [];
  }

  function hasOptionalComponents() {
    return getComponents().length > 1;
  }

  function getActiveSteps() {
    return hasOptionalComponents()
      ? STEPS_META
      : STEPS_META.filter((item) => item.id !== 5);
  }

  function getAdjacentStepId(currentId, delta) {
    const active = getActiveSteps();
    const idx = active.findIndex((item) => item.id === currentId);
    if (idx < 0) return currentId;
    const target = active[idx + delta];
    return target ? target.id : currentId;
  }

  function validateConfigDir(raw) {
    const val = String(raw || "").trim();
    if (!val || !/^(?:[A-Za-z]:[\\/]|\\\\)/.test(val)) {
      return "请输入有效的绝对配置路径";
    }
    const rest = /^[A-Za-z]:/.test(val) ? val.slice(2) : val;
    if (/[<>"|?*:]/.test(rest)) {
      return "配置路径包含非法字符";
    }
    return "";
  }

  function calcTotalSizeMB() {
    return getComponents().reduce((sum, comp) => {
      if (comp.required || state.selectedComponents[comp.id]) {
        return sum + Number(comp.size_mb || 0);
      }
      return sum;
    }, 0);
  }

  function getSelectedComponentSpecs() {
    return getComponents().filter(
      (comp) => comp.required || state.selectedComponents[comp.id]
    );
  }

  function escapeHtml(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function renderShadcnCheckbox({ checked = false, disabled = false, changeAction = "", dataAttrs = "", extraClass = "" }) {
    const changeAttr = changeAction ? `data-change="${escapeHtml(changeAction)}"` : "";
    return `
      <span class="shadcn-checkbox ${extraClass}" data-state="${checked ? "checked" : "unchecked"}" ${disabled ? 'data-disabled="true"' : ""}>
        <input type="checkbox" ${checked ? "checked" : ""} ${disabled ? "disabled" : ""} ${changeAttr} ${dataAttrs} class="sr-only" />
        <svg class="shadcn-check-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M20 6 9 17l-5-5" />
        </svg>
      </span>`;
  }

  function renderBranding() {
    const b = state.bootstrap?.branding;
    if (!b) return;
    const set = (id, val) => {
      const el = document.getElementById(id);
      if (el) el.textContent = val;
    };
    set("brandName", b.app_name);
    set("welcomeBadgeText", pickText(b.build_label_zh, b.build_label_en));
    set("welcomeAppName", b.app_name);
    set("welcomeTagline", pickText(b.tagline_zh, b.tagline_en));
    set("welcomeCoreSize", `${Number(b.core_size_mb).toFixed(1)} MB`);
    set("welcomeRuntimeBadge", b.runtime_badge_label);
    set("welcomeEcosystemBadge", pickText(b.ecosystem_badge_zh, b.ecosystem_badge_en));

    set("licenseModalTitle", pickText(b.license_title_zh, b.license_title_en));
    const bodyEl = document.getElementById("licenseModalBody");
    if (bodyEl && Array.isArray(b.license_sections)) {
      bodyEl.innerHTML = b.license_sections
        .map(
          (sec) => `
          <p>
            <strong class="text-ink">${escapeHtml(pickText(sec.title_zh, sec.title_en))}</strong>
            <span>${escapeHtml(pickText(sec.body_zh, sec.body_en))}</span>
          </p>`
        )
        .join("");
    }
  }

  function renderStaticI18n() {
    document.querySelectorAll("[data-i18n]").forEach((el) => {
      if (!el.dataset.i18nSource) {
        el.dataset.i18nSource = el.textContent.trim();
      }
      el.textContent = t(el.dataset.i18nSource);
    });
    document.querySelectorAll("[data-i18n-attrs]").forEach((el) => {
      const attr = el.dataset.i18nAttrs;
      if (!el.dataset.i18nAttrSource) {
        el.dataset.i18nAttrSource = el.getAttribute(attr) || "";
      }
      el.setAttribute(attr, t(el.dataset.i18nAttrSource));
    });
    const toggle = document.getElementById("languageToggle");
    if (toggle) {
      toggle.lang = isZh() ? "en" : "zh-CN";
      toggle.textContent = isZh() ? "English" : "中文";
      toggle.title = isZh() ? "Switch to English" : "切换到中文";
      toggle.setAttribute("aria-label", toggle.title);
    }
  }

  function renderSidebarSteps() {
    const list = document.getElementById("sidebarSteps");
    if (!list) return;
    const isUninstall = state.mode === "uninstall";
    const stepsMeta = isUninstall ? UNINSTALL_STEPS_META : getActiveSteps();
    list.innerHTML = stepsMeta.map((item, idx) => {
      const displayNum = idx + 1;
      const isCurrent = state.step === item.id;
      const isCompleted = state.step > item.id;
      const disabled = isUninstall
        ? state.uninstalling || state.uninstallDone || (state.step === 1 && item.id > 1)
        : state.installing || (state.step === 1 && !state.licenseAgreed && item.id > 1) || (state.step === 7 && item.id < 7);

      if (isCurrent) {
        return `
          <li>
            <button type="button" ${disabled ? "disabled" : ""} data-action="go-step" data-step="${item.id}" class="w-full flex items-center gap-3 px-3 py-2 rounded-lg bg-skywash text-azuretext font-semibold text-left transition-colors">
              <span class="badge-circle w-5 h-5 rounded-full bg-azure text-white text-[11px] font-semibold pointer-events-none">${displayNum}</span>
              <span class="whitespace-nowrap pointer-events-none">${t(item.title)}</span>
            </button>
          </li>`;
      }

      if (isCompleted) {
        return `
          <li>
            <button type="button" ${disabled ? "disabled" : ""} data-action="go-step" data-step="${item.id}" class="w-full flex items-center gap-3 px-3 py-2 rounded-lg text-ink font-medium hover:bg-white dark:hover:bg-white/5 transition-colors text-left disabled:opacity-60 disabled:cursor-not-allowed">
              <span class="badge-circle w-5 h-5 rounded-full bg-slate-200 dark:bg-slate-800 text-slate-600 dark:text-slate-300 pointer-events-none">
                <svg class="w-3 h-3" fill="none" stroke="currentColor" stroke-width="2.5" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7"/></svg>
              </span>
              <span class="whitespace-nowrap pointer-events-none">${t(item.title)}</span>
            </button>
          </li>`;
      }

      return `
        <li>
          <button type="button" ${disabled ? "disabled" : ""} data-action="go-step" data-step="${item.id}" class="w-full flex items-center gap-3 px-3 py-2 rounded-lg text-slate-400 dark:text-slate-500 font-normal hover:bg-white/80 dark:hover:bg-white/5 hover:text-slate-600 dark:hover:text-slate-300 transition-colors text-left disabled:opacity-50 disabled:cursor-not-allowed">
            <span class="badge-circle w-5 h-5 rounded-full bg-slate-100 dark:bg-slate-800/70 border border-slate-200/80 dark:border-slate-700/80 text-slate-400 dark:text-slate-500 text-[11px] pointer-events-none">${displayNum}</span>
            <span class="whitespace-nowrap pointer-events-none">${t(item.title)}</span>
          </button>
        </li>`;
    }).join("");
  }

  function hasRequiredEnvFailure() {
    return state.envItems.some((item) => item.required && item.status === "fail");
  }

  function needsElevation() {
    if (state.bootstrap?.is_elevated) return false;
    return state.installScope === "all_users" || Boolean(state.diskInfo?.requires_elevation);
  }

  function needsUninstallElevation() {
    if (state.bootstrap?.is_elevated) return false;
    return Boolean(state.uninstallInfo?.requires_elevation);
  }

  function resolveComponentLabel(compId) {
    const match = getComponents().find((c) => c.id === compId);
    if (match) return pickText(match.name_zh, match.name_en);
    return compId;
  }

  function buildUninstallStepHtml(animateStep) {
    const enterClass = animateStep ? "step-enter" : "";
    const appName = state.bootstrap?.branding?.app_name || "CodeAgent";
    const info = state.uninstallInfo || {
      install_dir: "",
      data_dir: "",
      version: state.bootstrap?.branding?.version || "2.4.0",
      scope: "current_user",
      components: [],
      requires_elevation: false,
      receipt_found: false,
    };

    if (state.step === 1) {
      const scopeLabel = info.scope === "all_users" ? t("所有用户（系统级）") : t("仅当前用户");
      const warningBanner = !info.receipt_found
        ? `<div class="mt-3 px-3.5 py-2.5 rounded-lg bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 text-[12px] font-medium">
             ${t("未在目录 {path} 中找到安装清单 (install-receipt.json)，可能已被卸载或文件不完整。", { path: `<span class="font-mono">${escapeHtml(info.install_dir)}</span>` })}
           </div>`
        : "";
      const compBadges = (info.components || []).length > 0
        ? info.components
            .map((id) => `<span class="px-2.5 py-0.5 rounded-full bg-skywash text-azuretext text-[11.5px] font-medium">${escapeHtml(resolveComponentLabel(id))}</span>`)
            .join("")
        : `<span class="text-[12px] text-subtle">-</span>`;

      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="pb-4 border-b border-hairline">
              <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("卸载 {app}", { app: escapeHtml(appName) })}</h2>
              <p class="text-[13px] text-muted mt-1">${t("将移除程序文件、快捷方式、PATH 及环境变量配置。")}</p>
            </div>

            ${warningBanner}

            <div class="mt-4 rounded-xl border border-hairline bg-surface px-4 divide-y divide-hairline">
              <div class="py-3 flex items-center justify-between text-[13px]">
                <span class="text-muted">${t("应用版本")}</span>
                <span class="font-semibold text-ink tabular-nums">${escapeHtml(appName)} v${escapeHtml(info.version)}</span>
              </div>
              <div class="py-3 flex items-center justify-between text-[13px]">
                <span class="text-muted">${t("安装范围")}</span>
                <span class="font-medium text-ink">${escapeHtml(scopeLabel)}</span>
              </div>
              <div class="py-3 flex items-start justify-between text-[13px] gap-6">
                <span class="text-muted shrink-0">${t("安装目录")}</span>
                <span class="min-w-0 break-all text-right font-mono text-[12px] text-ink">${escapeHtml(info.install_dir)}</span>
              </div>
              <div class="py-3 flex items-start justify-between text-[13px] gap-6">
                <span class="text-muted shrink-0">${t("配置目录")}</span>
                <span class="min-w-0 break-all text-right font-mono text-[12px] text-ink">${escapeHtml(info.data_dir)}</span>
              </div>
              <div class="py-3 flex items-start justify-between text-[13px] gap-6">
                <span class="text-muted shrink-0 mt-0.5">${t("已安装组件")}</span>
                <div class="flex flex-wrap justify-end gap-1.5">${compBadges}</div>
              </div>
            </div>

            <label class="mt-4 py-2.5 px-3.5 rounded-xl border border-hairline bg-surface flex items-start gap-3 cursor-pointer">
              ${renderShadcnCheckbox({
                checked: state.removeDataDir,
                disabled: !info.receipt_found,
                changeAction: "toggle-remove-data",
                extraClass: "mt-[2px]",
              })}
              <div>
                <div class="text-[13px] leading-[20px] font-medium text-ink">${t("同时删除配置目录")}</div>
                <div class="text-[11.5px] text-subtle mt-0.5">${t("勾选后会清除用户配置、MCP 设置与技能资产，且无法恢复。")}</div>
              </div>
            </label>
          </div>
        </div>`;
    }

    if (state.step === 2) {
      const logCount = state.installLogs.length === 1 ? t("1 条记录") : t("{count} 条记录", { count: state.installLogs.length });
      const logsHtml = state.installLogs
        .map((log) => {
          const color = log.level === "error" ? "text-red-500" : "text-muted";
          return `<div class="leading-[1.7] ${color}">[${escapeHtml(log.time)}] ${escapeHtml(pickText(log.log_zh, log.log_en))}</div>`;
        })
        .join("");

      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="flex items-end justify-between pb-4 border-b border-hairline">
              <div>
                <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("正在卸载 {app}", { app: escapeHtml(appName) })}</h2>
                <p id="installStageText" class="text-[13px] text-muted mt-1">${escapeHtml(pickText(state.installStageZh, state.installStageEn))}</p>
              </div>
              <div id="installPercentText" class="text-[28px] font-bold text-azuretext tabular-nums leading-none">${state.installProgress}%</div>
            </div>

            <div class="mt-4 mb-4">
              <div class="w-full h-2.5 rounded-full bg-surface overflow-hidden">
                <div id="installProgressBar" class="h-full rounded-full ${state.uninstallError ? "bg-red-500" : "bg-azure"} transition-[width] duration-150" style="width: ${state.installProgress}%"></div>
              </div>
              <div class="flex items-center justify-between mt-2 text-[11.5px] text-subtle tabular-nums gap-4">
                <span class="truncate">${t("目录：{path}", { path: escapeHtml(info.install_dir) })}</span>
              </div>
            </div>

            <div>
              <div class="flex items-center justify-between mb-1.5">
                <span class="text-[12px] font-semibold text-muted">${t("卸载日志")}</span>
                <span id="installLogCount" class="text-[11.5px] text-subtle tabular-nums">${logCount}</span>
              </div>
              <div id="installLogBox" class="install-log-box h-[196px] overflow-y-auto rounded-lg bg-surface border border-hairline px-3.5 py-2.5 font-mono text-[11.5px]">
                ${logsHtml}
              </div>
            </div>
          </div>
        </div>`;
    }

    const subtitle = state.removeDataDir
      ? t("程序文件、系统集成配置及配置目录均已清理完毕。")
      : t("程序文件与系统集成配置已清理完毕，配置目录已保留。");
    const dataBadge = state.removeDataDir
      ? `<span class="px-2 py-0.5 rounded-full bg-red-500/15 text-red-600 dark:text-red-400 text-[11px] font-medium shrink-0">${t("已删除")}</span>`
      : `<span class="px-2 py-0.5 rounded-full bg-successwash text-successtext text-[11px] font-medium shrink-0">${t("已保留")}</span>`;

    return `
      <div class="${enterClass} flex flex-col h-full justify-center">
        <div class="flex flex-col items-center gap-3 text-center">
          <div class="w-12 h-12 rounded-full bg-success text-white flex items-center justify-center shrink-0">
            <svg class="w-6 h-6" fill="none" stroke="currentColor" stroke-width="2.4" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7"/></svg>
          </div>
          <div>
            <h2 class="text-[23px] font-bold tracking-tight text-ink">${t("{app} 已卸载完成", { app: escapeHtml(appName) })}</h2>
            <p class="text-[13px] text-muted mt-0.5">${subtitle}</p>
          </div>
        </div>

        <div class="mt-6 w-full max-w-[480px] self-center rounded-xl border border-hairline bg-surface px-4 divide-y divide-hairline">
          <div class="py-3.5 flex items-center justify-between text-[13px]">
            <span class="text-muted">${t("已卸载版本")}</span>
            <span class="font-semibold text-ink tabular-nums">${escapeHtml(appName)} v${escapeHtml(info.version)}</span>
          </div>
          <div class="py-3.5 flex items-start justify-between text-[13px] gap-6">
            <span class="text-muted shrink-0">${t("原安装目录")}</span>
            <span class="min-w-0 break-all text-right font-mono text-[12px] text-ink">${escapeHtml(info.install_dir)}</span>
          </div>
          <div class="py-3.5 flex items-center justify-between text-[13px] gap-4">
            <span class="text-muted shrink-0">${t("配置目录")}</span>
            <div class="flex items-center gap-2 min-w-0 justify-end">
              <span class="truncate font-mono text-[12px] text-ink">${escapeHtml(info.data_dir)}</span>
              ${dataBadge}
            </div>
          </div>
        </div>
      </div>`;
  }

  function buildStepHtml(animateStep) {
    const enterClass = animateStep ? "step-enter" : "";
    const totalMB = calcTotalSizeMB().toFixed(1);

    if (state.step === 2) {
      const b = state.bootstrap?.branding;
      const envSubtitle = b?.env_check_subtitle_zh
        ? pickText(b.env_check_subtitle_zh, b.env_check_subtitle_en)
        : t("自动核验操作系统、磁盘可用空间、系统内存、终端环境与运行进程状态。");
      const items = state.envItems;
      const passedCount = items.filter((i) => i.status === "pass").length;
      const failedRequired = hasRequiredEnvFailure();

      const rows = items.map((item) => {
        const isChecking = state.envChecking;
        const status = item.status;
        const icon = isChecking
          ? `<span class="w-6 h-6 rounded-full bg-skywash text-azure flex items-center justify-center shrink-0"><svg class="w-3.5 h-3.5 spin-soft" fill="none" stroke="currentColor" stroke-width="2.2" viewBox="0 0 24 24"><path stroke-linecap="round" d="M12 3a9 9 0 0 1 9 9"/></svg></span>`
          : status === "pass"
          ? `<span class="w-6 h-6 rounded-full bg-success text-white flex items-center justify-center shrink-0"><svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" stroke-width="2.5" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7"/></svg></span>`
          : status === "warn"
          ? `<span class="w-6 h-6 rounded-full bg-amber-500 text-white flex items-center justify-center shrink-0 text-[12px] font-bold">!</span>`
          : `<span class="w-6 h-6 rounded-full bg-red-500 text-white flex items-center justify-center shrink-0 text-[12px] font-bold">×</span>`;

        const badgeClass = isChecking
          ? "bg-surface text-subtle"
          : status === "pass"
          ? "bg-successwash text-successtext"
          : status === "warn"
          ? "bg-amber-500/15 text-amber-600 dark:text-amber-400"
          : "bg-red-500/15 text-red-600 dark:text-red-400";

        const badgeText = isChecking
          ? t("检测中")
          : pickText(item.badge_zh, item.badge_en);

        return `
          <div class="py-3.5 flex items-center justify-between">
            <div class="flex items-center gap-3.5 min-w-0">
              ${icon}
              <div class="min-w-0">
                <div class="text-[14px] font-semibold text-ink">${escapeHtml(pickText(item.label_zh, item.label_en))}</div>
                <div class="text-[12.5px] text-muted mt-0.5 tabular-nums truncate">${isChecking ? t("正在检测本机环境参数...") : escapeHtml(pickText(item.detail_zh, item.detail_en))}</div>
              </div>
            </div>
            <span class="text-[12px] font-medium px-2.5 py-0.5 rounded-full shrink-0 ml-3 ${badgeClass}">
              ${escapeHtml(badgeText)}
            </span>
          </div>`;
      }).join("");

      const summaryText = state.envChecking
        ? t("正在扫描硬件与运行时...")
        : failedRequired
        ? t("存在未通过的必需环境检测项")
        : t("{passed} / {total} 项环境要求已通过", { passed: passedCount, total: items.length });

      const summaryColor = state.envChecking
        ? "text-azuretext"
        : failedRequired
        ? "text-red-600 dark:text-red-400"
        : "text-successtext";

      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="flex items-end justify-between pb-4">
              <div>
                <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("环境检测")}</h2>
                <p class="text-[13px] text-muted mt-1">${escapeHtml(envSubtitle)}</p>
              </div>
              <button type="button" data-action="rerun-env" ${state.envChecking ? "disabled" : ""} class="btn-secondary-ca h-[34px] px-3.5 rounded-lg text-[12.5px] font-medium flex items-center gap-1.5 shrink-0">
                <svg class="w-3.5 h-3.5 pointer-events-none ${state.envChecking ? "spin-soft" : ""}" fill="none" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M4 4v5h5M20 20v-5h-5M20 9A8 8 0 0 0 6.3 5.3L4 9m16 6l-2.3 3.7A8 8 0 0 1 4 15"/></svg>
                <span class="pointer-events-none">${state.envChecking ? t("检测中...") : t("重新检测")}</span>
              </button>
            </div>
            <div class="mt-1 rounded-xl border border-hairline bg-surface px-4 divide-y divide-hairline max-h-[330px] overflow-y-auto components-scroll">${rows}</div>
          </div>
          <div class="flex items-center justify-end pt-3 text-[12px] text-subtle tabular-nums">
            <span class="${summaryColor} font-medium">${summaryText}</span>
          </div>
        </div>`;
    }

    if (state.step === 3) {
      const isUser = state.installScope === "current_user";
      const isAll = state.installScope === "all_users";
      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="pb-4 border-b border-hairline">
              <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("安装选项")}</h2>
              <p class="text-[13px] text-muted mt-1">${t("设置安装范围与系统集成方式，下一步将确认安装位置。")}</p>
            </div>

            <div class="py-4 border-b border-hairline">
              <div class="flex items-center justify-between mb-2.5">
                <span class="text-[13px] font-semibold text-ink">${t("安装范围")}</span>
                ${state.bootstrap?.is_elevated ? `<span class="text-[11.5px] text-successtext font-medium">${t("当前已取得管理员权限")}</span>` : ""}
              </div>
              <div class="grid grid-cols-2 gap-3.5">
                <button type="button" data-action="set-scope" data-scope="current_user" class="text-left px-3.5 py-3 rounded-lg border transition-all ${isUser ? "border-azure bg-skywash" : "border-hairline bg-white dark:bg-[#151A23] hover:bg-surface"}">
                  <div class="flex items-center justify-between pointer-events-none">
                    <span class="text-[13px] font-semibold text-ink">${t("仅为当前用户安装")}</span>
                    <span class="w-4 h-4 rounded-full border-2 flex items-center justify-center ${isUser ? "border-azure" : "border-slate-300 dark:border-slate-600"}">
                      ${isUser ? '<span class="w-2 h-2 rounded-full bg-azure"></span>' : ""}
                    </span>
                  </div>
                  <p class="text-[11.5px] text-muted mt-1 pointer-events-none">${t("推荐 · 无需管理员权限，数据独立存放")}</p>
                </button>

                <button type="button" data-action="set-scope" data-scope="all_users" class="text-left px-3.5 py-3 rounded-lg border transition-all ${isAll ? "border-azure bg-skywash" : "border-hairline bg-white dark:bg-[#151A23] hover:bg-surface"}">
                  <div class="flex items-center justify-between pointer-events-none">
                    <span class="text-[13px] font-semibold text-ink">${t("为所有用户安装")}</span>
                    <span class="w-4 h-4 rounded-full border-2 flex items-center justify-center ${isAll ? "border-azure" : "border-slate-300 dark:border-slate-600"}">
                      ${isAll ? '<span class="w-2 h-2 rounded-full bg-azure"></span>' : ""}
                    </span>
                  </div>
                  <p class="text-[11.5px] text-muted mt-1 pointer-events-none">${t("安装至 Program Files，需 UAC 权限")}</p>
                </button>
              </div>
            </div>

            <div class="pt-2 divide-y divide-hairline">
              <label class="py-3 flex items-start gap-3 cursor-pointer">
                ${renderShadcnCheckbox({
                  checked: state.options.desktopShortcut,
                  changeAction: "toggle-option",
                  dataAttrs: 'data-option="desktopShortcut"',
                  extraClass: "mt-[2px]",
                })}
                <div>
                  <div class="text-[13.5px] leading-[20px] font-medium text-ink">${t("创建桌面快捷方式")}</div>
                  <div class="text-[12px] text-subtle mt-0.5">${t("在桌面添加 CodeAgent 启动图标")}</div>
                </div>
              </label>

              <label class="py-3 flex items-start gap-3 cursor-pointer">
                ${renderShadcnCheckbox({
                  checked: state.options.addToPath,
                  changeAction: "toggle-option",
                  dataAttrs: 'data-option="addToPath"',
                  extraClass: "mt-[2px]",
                })}
                <div>
                  <div class="text-[13.5px] leading-[20px] font-medium text-ink">${t("将 {command} 命令加入 PATH", { command: '<code class="px-1.5 py-0.5 rounded bg-surface text-azuretext text-[12px] font-mono">codeagent</code>' })}</div>
                  <div class="text-[12px] text-subtle mt-0.5">${t("支持在任意终端直接调用 CLI 命令")}</div>
                </div>
              </label>
            </div>
          </div>
        </div>`;
    }

    if (state.step === 4) {
      const disk = state.diskInfo || { drive: "C:", free_gb: 0, valid: true };
      const freeGB = Number(disk.free_gb || 0);
      const usagePercent = freeGB > 0 ? Math.max(2, Math.min(100, (Number(totalMB) / (freeGB * 1024)) * 100)).toFixed(2) : "100";
      const diskStatusLabel = disk.valid ? t("空间充裕") : escapeHtml(pickText(disk.error_zh, disk.error_en) || t("空间不足"));
      const diskStatusClass = disk.valid ? "text-successtext" : "text-red-600 dark:text-red-400";
      const configDirErr = validateConfigDir(state.dataDir);
      const prevBanner = state.previousInstall
        ? `<div class="mt-3 px-3.5 py-2 rounded-lg bg-skywash text-azuretext border border-azure/20 text-[12px] font-medium flex items-center gap-2">
             <span class="w-1.5 h-1.5 rounded-full bg-azure shrink-0"></span>
             <span>${t("已检测到本机已安装 v{version}，已自动恢复上次的目录、组件与选项配置。", { version: escapeHtml(state.previousInstall.version) })}</span>
           </div>`
        : "";

      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="pb-4 border-b border-hairline">
              <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("安装位置")}</h2>
              <p class="text-[13px] text-muted mt-1">${t("确认或修改安装目录与配置目录。")}</p>
            </div>

            ${prevBanner}

            <div class="divide-y divide-hairline">
              <div class="py-5">
                <div class="flex items-center justify-between mb-2">
                  <label class="text-[13.5px] font-semibold text-ink">${t("安装目录")}</label>
                  <span class="text-[12px] text-subtle">${t("主程序与扩展二进制文件")}</span>
                </div>
                <div class="flex items-center gap-2.5">
                  <input id="installDirInput" type="text" value="${escapeHtml(state.installDir)}" data-change="install-dir-input" class="flex-1 h-[40px] px-3.5 rounded-lg bg-surface border border-hairline text-[12.5px] text-ink font-mono focus:outline-none focus:border-azure" />
                  <button type="button" data-action="browse-install-dir" class="btn-secondary-ca h-[40px] px-4 rounded-lg text-[13px] font-medium">${t("更改")}</button>
                </div>
              </div>

              <div class="py-5">
                <div class="flex items-center justify-between mb-2">
                  <label class="text-[13.5px] font-semibold text-ink">${t("配置目录")}</label>
                  <span class="text-[12px] text-subtle">${t("默认位于用户目录 .cac（settings.json、MCP 与技能）")}</span>
                </div>
                <div class="flex items-center gap-2.5">
                  <input id="dataDirInput" type="text" value="${escapeHtml(state.dataDir)}" data-change="data-dir-input" class="flex-1 h-[40px] px-3.5 rounded-lg bg-surface border border-hairline text-[12.5px] text-ink font-mono focus:outline-none focus:border-azure" />
                  <button type="button" data-action="browse-data-dir" class="btn-secondary-ca h-[40px] px-4 rounded-lg text-[13px] font-medium">${t("更改")}</button>
                </div>
                <div id="dataDirError" class="text-[12px] text-red-600 dark:text-red-400 mt-1 ${configDirErr ? "" : "hidden"}">${configDirErr ? escapeHtml(t(configDirErr)) : ""}</div>
              </div>
            </div>
          </div>

          <div class="pt-4 border-t border-hairline">
            <div class="flex items-center justify-between text-[12.5px] mb-2 tabular-nums">
              <div class="flex items-center gap-4">
                <span class="text-muted">${t("磁盘 {drive} 剩余 {space}", { drive: `<strong id="diskDriveLabel" class="text-ink font-semibold">${escapeHtml(disk.drive)}</strong>`, space: `<strong id="diskFreeLabel" class="text-ink font-semibold">${freeGB.toFixed(1)} GB</strong>` })}</span>
                <span class="text-slate-300">|</span>
                <span class="text-muted">${t("预计占用 {size}", { size: `<strong class="text-azuretext font-semibold">${totalMB} MB</strong>` })}</span>
              </div>
              <span id="diskStatusLabel" class="text-[12px] ${diskStatusClass} font-medium">${diskStatusLabel}</span>
            </div>
            <div class="w-full h-1.5 rounded-full bg-surface overflow-hidden">
              <div id="diskUsageBar" class="h-full rounded-full ${disk.valid ? "bg-azure" : "bg-red-500"}" style="width: ${usagePercent}%"></div>
            </div>
          </div>
        </div>`;
    }

    if (state.step === 5) {
      const comps = getComponents();
      const rows = comps.map((comp) => {
        const checked = comp.required || Boolean(state.selectedComponents[comp.id]);
        const name = pickText(comp.name_zh, comp.name_en);
        const desc = pickText(comp.desc_zh, comp.desc_en);
        const sizeStr = comp.required
          ? `${Number(comp.size_mb).toFixed(1)} MB`
          : `+${Number(comp.size_mb).toFixed(1)} MB`;
        const sizeCls = comp.required ? "text-ink" : checked ? "text-azuretext" : "text-subtle";

        return `
          <div class="py-3 flex items-center justify-between gap-4">
            <div class="flex items-start gap-3 min-w-0">
              <label class="inline-flex items-center ${comp.required ? "cursor-not-allowed" : "cursor-pointer"} mt-[2px]">
                ${renderShadcnCheckbox({
                  checked,
                  disabled: comp.required,
                  changeAction: comp.required ? "" : "toggle-component",
                  dataAttrs: `data-component="${escapeHtml(comp.id)}"`,
                })}
              </label>
              <div class="min-w-0">
                <div class="flex items-center gap-2 leading-[20px]">
                  <span class="text-[13.5px] font-semibold text-ink">${escapeHtml(name)}</span>
                  ${comp.required ? `<span class="px-2 py-0.5 rounded-full bg-skywash text-azuretext text-[11px] leading-none font-medium">${t("随程序安装")}</span>` : ""}
                </div>
                <div class="text-[12px] text-muted mt-0.5 truncate">${escapeHtml(desc)}</div>
              </div>
            </div>
            <span class="text-[12px] font-medium tabular-nums shrink-0 ${sizeCls}">${sizeStr}</span>
          </div>`;
      }).join("");

      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="flex items-end justify-between pb-3.5 border-b border-hairline">
              <div>
                <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("组件选择")}</h2>
                <p class="text-[13px] text-muted mt-1">${t("必选基础组件随程序安装，其余模块可按需选择。")}</p>
              </div>
              <div class="text-right tabular-nums shrink-0">
                <div class="text-[11.5px] text-subtle">${t("预计总占用")}</div>
                <div class="text-[16px] font-bold text-azuretext">${totalMB} MB</div>
              </div>
            </div>

            <div class="divide-y divide-hairline border-b border-hairline max-h-[340px] overflow-y-auto components-scroll">
              ${rows}
            </div>
          </div>
        </div>`;
    }

    if (state.step === 6) {
      const count = getSelectedComponentSpecs().length;
      const summary = count === 1 ? "共 1 项组件 · {size} MB" : "共 {count} 项组件 · {size} MB";
      const logCount = state.installLogs.length === 1 ? t("1 条记录") : t("{count} 条记录", { count: state.installLogs.length });
      const logsHtml = state.installLogs
        .map((log) => {
          const color = log.level === "error" ? "text-red-500" : "text-muted";
          return `<div class="leading-[1.7] ${color}">[${escapeHtml(log.time)}] ${escapeHtml(pickText(log.log_zh, log.log_en))}</div>`;
        })
        .join("");

      return `
        <div class="${enterClass} flex flex-col h-full justify-between">
          <div>
            <div class="flex items-end justify-between pb-4 border-b border-hairline">
              <div>
                <h2 class="text-[22px] font-bold tracking-tight text-ink">${t("正在安装 CodeAgent")}</h2>
                <p id="installStageText" class="text-[13px] text-muted mt-1">${escapeHtml(pickText(state.installStageZh, state.installStageEn))}</p>
              </div>
              <div id="installPercentText" class="text-[28px] font-bold text-azuretext tabular-nums leading-none">${state.installProgress}%</div>
            </div>

            <div class="mt-4 mb-4">
              <div class="w-full h-2.5 rounded-full bg-surface overflow-hidden">
                <div id="installProgressBar" class="h-full rounded-full ${state.installError ? "bg-red-500" : "bg-azure"} transition-[width] duration-150" style="width: ${state.installProgress}%"></div>
              </div>
              <div class="flex items-center justify-between mt-2 text-[11.5px] text-subtle tabular-nums gap-4">
                <span class="truncate">${t("目录：{path}", { path: escapeHtml(state.installDir) })}</span>
                <span class="shrink-0">${t(summary, { count, size: totalMB })}</span>
              </div>
            </div>

            <div>
              <div class="flex items-center justify-between mb-1.5">
                <span class="text-[12px] font-semibold text-muted">${t("安装日志")}</span>
                <span id="installLogCount" class="text-[11.5px] text-subtle tabular-nums">${logCount}</span>
              </div>
              <div id="installLogBox" class="install-log-box h-[196px] overflow-y-auto rounded-lg bg-surface border border-hairline px-3.5 py-2.5 font-mono text-[11.5px]">
                ${logsHtml}
              </div>
            </div>
          </div>
        </div>`;
    }

    const b = state.bootstrap?.branding;
    const versionText = b ? `${b.app_name} v${b.version} (x64)` : "CodeAgent v2.4.0 (x64)";
    const installedComps = getSelectedComponentSpecs();

    return `
      <div class="${enterClass} flex flex-col h-full justify-center">
        <div class="flex flex-col items-center gap-3 text-center">
          <div class="w-12 h-12 rounded-full bg-success text-white flex items-center justify-center shrink-0">
            <svg class="w-6 h-6" fill="none" stroke="currentColor" stroke-width="2.4" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7"/></svg>
          </div>
          <div>
            <h2 class="text-[23px] font-bold tracking-tight text-ink">${t("CodeAgent 安装完成")}</h2>
            <p class="text-[13px] text-muted mt-0.5">${t("应用已成功部署至本机，您可以关闭安装器或立即启动体验。")}</p>
          </div>
        </div>

        <div class="mt-6 w-full max-w-[480px] self-center rounded-xl border border-hairline bg-surface px-4 divide-y divide-hairline">
          <div class="py-3.5 flex items-center justify-between text-[13px]">
            <span class="text-muted">${t("应用版本")}</span>
            <span class="font-semibold text-ink tabular-nums">${escapeHtml(versionText)}</span>
          </div>
          <div class="py-3.5 flex items-start justify-between text-[13px] gap-6">
            <span class="text-muted shrink-0">${t("安装目录")}</span>
            <span class="min-w-0 break-all text-right font-mono text-[12px] text-ink">${escapeHtml(state.receipt?.install_dir || state.installDir)}</span>
          </div>
          <div class="py-3.5 flex items-start justify-between text-[13px] gap-6">
            <span class="text-muted shrink-0">${t("配置目录")}</span>
            <span class="min-w-0 break-all text-right font-mono text-[12px] text-ink">${escapeHtml(state.receipt?.data_dir || state.dataDir)}</span>
          </div>
          <div class="py-3.5 flex items-start justify-between text-[13px] gap-6">
            <span class="text-muted shrink-0 mt-0.5">${t("已安装组件")}</span>
            <div class="flex flex-wrap justify-end gap-1.5">
              ${installedComps.map((c) => `<span class="px-2.5 py-0.5 rounded-full bg-skywash text-azuretext text-[11.5px] font-medium">${escapeHtml(pickText(c.name_zh, c.name_en))}</span>`).join("")}
            </div>
          </div>
        </div>
      </div>`;
  }

  function renderFooter() {
    const footer = document.getElementById("installerFooter");
    if (!footer) return;

    if (state.mode === "uninstall") {
      if (state.step === 1) {
        const canUninstall = Boolean(state.uninstallInfo?.receipt_found);
        const btnLabel = needsUninstallElevation() ? t("请求管理员权限并卸载") : t("开始卸载");
        footer.innerHTML = `
          <button type="button" data-action="close" class="btn-secondary-ca h-[38px] px-5 rounded-lg text-[13.5px] font-medium">
            ${t("取消")}
          </button>
          <button type="button" ${canUninstall ? "" : "disabled"} data-action="start-uninstall" class="h-[38px] px-6 rounded-lg text-[13.5px] font-medium bg-red-600 hover:bg-red-700 text-white transition-colors disabled:opacity-45 disabled:cursor-not-allowed">
            ${btnLabel}
          </button>`;
        return;
      }

      if (state.step === 2) {
        const hint = state.uninstallError
          ? t("卸载失败，请查看下方日志")
          : state.uninstallDone
          ? t("卸载已完成，即将跳转...")
          : t("请勿关闭窗口，正在清理程序与系统集成配置...");
        footer.innerHTML = `
          <span class="text-[12.5px] ${state.uninstallError ? "text-red-500" : "text-subtle"} tabular-nums">${hint}</span>
          <div class="flex items-center gap-2.5">
            ${state.uninstallError ? `<button type="button" data-action="retry-uninstall" class="btn-secondary-ca h-[38px] px-4 rounded-lg text-[13px] font-medium">${t("重试卸载")}</button>` : ""}
            <button type="button" ${state.uninstallDone ? "" : "disabled"} data-action="go-step" data-step="3" class="btn-primary-ca h-[38px] px-6 rounded-lg text-[13.5px] font-medium">${t("查看结果")}</button>
          </div>`;
        return;
      }

      footer.innerHTML = `
        <div class="ml-auto flex items-center gap-2.5">
          <button type="button" data-action="close" class="btn-primary-ca h-[38px] px-6 rounded-lg text-[13.5px] font-medium">${t("关闭")}</button>
        </div>`;
      return;
    }

    if (state.step === 1) {
      footer.innerHTML = `
        <label class="inline-flex items-center gap-2 text-[13px] text-muted cursor-pointer select-none">
          ${renderShadcnCheckbox({
            checked: state.licenseAgreed,
            changeAction: "toggle-license",
          })}
          <span class="whitespace-nowrap leading-none">
            ${t("我已阅读并同意")}
            <button type="button" data-action="open-license" class="text-azuretext hover:underline font-medium">${t("《软件许可协议》")}</button>
          </span>
        </label>
        <button type="button" ${state.licenseAgreed ? "" : "disabled"} data-action="go-step" data-step="2" class="btn-primary-ca h-[38px] px-7 rounded-lg text-[13.5px] font-medium">
          ${t("继续")}
        </button>`;
      return;
    }

    if (state.step === 6) {
      const hint = state.installError
        ? t("安装失败，请查看下方日志")
        : state.installDone
        ? t("安装已完成，即将跳转...")
        : t("请勿关闭窗口，正在写入本地文件...");
      footer.innerHTML = `
        <span class="text-[12.5px] ${state.installError ? "text-red-500" : "text-subtle"} tabular-nums">${hint}</span>
        <div class="flex items-center gap-2.5">
          ${state.installError ? `<button type="button" data-action="retry-install" class="btn-secondary-ca h-[38px] px-4 rounded-lg text-[13px] font-medium">${t("重试安装")}</button>` : ""}
          <button type="button" ${state.installDone ? "" : "disabled"} data-action="go-step" data-step="7" class="btn-primary-ca h-[38px] px-6 rounded-lg text-[13.5px] font-medium">${t("查看结果")}</button>
        </div>`;
      return;
    }

    if (state.step === 7) {
      footer.innerHTML = `
        <div class="ml-auto flex items-center gap-2.5">
          <button type="button" data-action="close" class="btn-secondary-ca h-[38px] px-4 rounded-lg text-[13px] font-medium">${t("关闭安装器")}</button>
          <button type="button" data-action="launch-and-close" class="btn-primary-ca h-[38px] px-6 rounded-lg text-[13.5px] font-medium">${t("完成并启动 CodeAgent")}</button>
        </div>`;
      return;
    }

    const prevStep = getAdjacentStepId(state.step, -1);
    const nextStep = getAdjacentStepId(state.step, 1);
    const primaryLabel = nextStep === 6
      ? (needsElevation() ? t("请求管理员权限并安装") : (state.isUpgrade ? t("开始更新") : t("开始安装")))
      : t("继续");
    const hasInvalidConfigDir = Boolean(validateConfigDir(state.dataDir));
    const nextDisabled =
      (state.step === 2 && (state.envChecking || hasRequiredEnvFailure())) ||
      (state.step === 4 && ((state.diskInfo && !state.diskInfo.valid) || hasInvalidConfigDir));

    footer.innerHTML = `
      <button type="button" data-action="go-step" data-step="${prevStep}" class="btn-secondary-ca h-[38px] px-5 rounded-lg text-[13.5px] font-medium">
        ${t("上一步")}
      </button>
      <button type="button" ${nextDisabled ? "disabled" : ""} data-action="go-step" data-step="${nextStep}" class="btn-primary-ca h-[38px] px-7 rounded-lg text-[13.5px] font-medium">
        ${primaryLabel}
      </button>`;
  }

  function renderApp(animateStep = false) {
    const step1View = document.getElementById("step1View");
    const dynamicWrapper = document.getElementById("stepDynamicWrapper");
    const dynamicView = document.getElementById("stepDynamicView");
    const closeBtn = document.getElementById("winCloseBtn");
    if (closeBtn) closeBtn.disabled = state.installing || state.uninstalling;

    renderSidebarSteps();

    if (state.mode === "uninstall") {
      step1View.classList.add("hidden");
      dynamicWrapper.classList.remove("hidden");
      dynamicWrapper.classList.add("flex");
      dynamicView.innerHTML = buildUninstallStepHtml(animateStep);
      const logBox = dynamicView.querySelector(".install-log-box");
      if (logBox) logBox.scrollTop = logBox.scrollHeight;
    } else if (state.step === 1) {
      step1View.classList.remove("hidden", "step-enter");
      if (animateStep) {
        void step1View.offsetWidth;
        step1View.classList.add("step-enter");
      }
      dynamicWrapper.classList.add("hidden");
      dynamicWrapper.classList.remove("flex");
    } else {
      step1View.classList.add("hidden");
      dynamicWrapper.classList.remove("hidden");
      dynamicWrapper.classList.add("flex");
      dynamicView.innerHTML = buildStepHtml(animateStep);
      const logBox = dynamicView.querySelector(".install-log-box");
      if (logBox) logBox.scrollTop = logBox.scrollHeight;
    }

    renderFooter();
  }

  async function rerunEnvCheck() {
    if (state.envChecking) return;
    state.envChecking = true;
    renderApp(false);
    try {
      state.envItems = await Bridge.runEnvChecks(state.installDir);
      state.envCheckedDir = state.installDir;
      showToast("本机环境检测完成");
    } catch (err) {
      showToast(String(err));
    } finally {
      state.envChecking = false;
      renderApp(false);
    }
  }

  function updateDiskFooterInPlace() {
    const disk = state.diskInfo;
    if (!disk || state.step !== 4) return;
    const totalMB = calcTotalSizeMB();
    const freeGB = Number(disk.free_gb || 0);
    const usagePercent = freeGB > 0 ? Math.max(2, Math.min(100, (totalMB / (freeGB * 1024)) * 100)).toFixed(2) : "100";
    const driveEl = document.getElementById("diskDriveLabel");
    const freeEl = document.getElementById("diskFreeLabel");
    const statusEl = document.getElementById("diskStatusLabel");
    const barEl = document.getElementById("diskUsageBar");
    if (driveEl) driveEl.textContent = disk.drive;
    if (freeEl) freeEl.textContent = `${freeGB.toFixed(1)} GB`;
    if (statusEl) {
      statusEl.textContent = disk.valid ? t("空间充裕") : (pickText(disk.error_zh, disk.error_en) || t("空间不足"));
      statusEl.className = `text-[12px] ${disk.valid ? "text-successtext" : "text-red-600 dark:text-red-400"} font-medium`;
    }
    if (barEl) {
      barEl.className = `h-full rounded-full ${disk.valid ? "bg-azure" : "bg-red-500"}`;
      barEl.style.width = `${usagePercent}%`;
    }
    renderFooter();
  }

  function updateConfigDirValidationInPlace() {
    if (state.step !== 4) return;
    const errKey = validateConfigDir(state.dataDir);
    const errEl = document.getElementById("dataDirError");
    if (errEl) {
      errEl.textContent = errKey ? t(errKey) : "";
      errEl.classList.toggle("hidden", !errKey);
    }
    renderFooter();
  }

  let diskCheckSeq = 0;
  async function refreshDiskInfo(fullRender = true) {
    const seq = ++diskCheckSeq;
    try {
      const info = await Bridge.inspectDiskSpace(state.installDir);
      if (seq !== diskCheckSeq) return;
      state.diskInfo = info;
      if (state.step === 4) {
        if (fullRender) renderApp(false);
        else updateDiskFooterInPlace();
      }
    } catch (err) {
      if (seq === diskCheckSeq) showToast(String(err));
    }
  }

  function buildInstallOptions() {
    const selected = getComponents()
      .filter((c) => !c.required && state.selectedComponents[c.id])
      .map((c) => c.id);
    return {
      install_dir: state.installDir,
      data_dir: state.dataDir,
      scope: state.installScope,
      selected_components: selected,
      desktop_shortcut: state.options.desktopShortcut,
      add_to_path: state.options.addToPath,
      auto_start: false,
      upgrade: Boolean(state.isUpgrade),
      silent: false,
      register_uninstaller: true,
    };
  }

  function appendProgressLog(event) {
    state.installProgress = event.percent;
    state.installStageZh = event.stage_zh;
    state.installStageEn = event.stage_en;
    state.installLogs.push(event);

    const barEl = document.getElementById("installProgressBar");
    const pctEl = document.getElementById("installPercentText");
    const stageEl = document.getElementById("installStageText");
    const countEl = document.getElementById("installLogCount");
    const boxEl = document.getElementById("installLogBox");

    if (barEl) barEl.style.width = `${event.percent}%`;
    if (pctEl) pctEl.textContent = `${event.percent}%`;
    if (stageEl) stageEl.textContent = pickText(event.stage_zh, event.stage_en);
    if (countEl) {
      const n = state.installLogs.length;
      countEl.textContent = n === 1 ? t("1 条记录") : t("{count} 条记录", { count: n });
    }
    if (boxEl) {
      const line = document.createElement("div");
      line.className = `leading-[1.7] log-line-enter ${event.level === "error" ? "text-red-500" : "text-muted"}`;
      line.textContent = `[${event.time}] ${pickText(event.log_zh, event.log_en)}`;
      boxEl.appendChild(line);
      boxEl.scrollTop = boxEl.scrollHeight;
    }
  }

  async function beginInstall() {
    if (state.installing) return;
    const opts = buildInstallOptions();

    if (needsElevation()) {
      if (state.elevating) return;
      state.elevating = true;
      showToast("需要管理员权限才能安装到所选目录或范围，正在请求 UAC 授权...");
      try {
        // Backend hides this window once UAC succeeds and blocks until the elevated child exits
        // before calling app.exit(code), preventing NSIS from deleting $PLUGINSDIR\payload early.
        await Bridge.requestElevation(opts);
      } catch (err) {
        state.elevating = false;
        showToast("用户取消了 UAC 提权");
      }
      return;
    }

    state.installing = true;
    state.installDone = false;
    state.installError = null;
    state.installProgress = 0;
    state.installLogs = [];
    renderApp(false);

    try {
      const receipt = await Bridge.startInstall(opts, appendProgressLog);
      state.receipt = receipt;
      state.installDone = true;
      state.installing = false;
      renderFooter();
      setTimeout(() => {
        if (state.step === 6 && state.installDone) {
          goToStep(7);
        }
      }, 650);
    } catch (err) {
      state.installing = false;
      state.installError = String(err);
      appendProgressLog({
        percent: state.installProgress,
        stage_zh: "安装失败",
        stage_en: "Installation failed",
        time: new Date().toTimeString().slice(0, 8),
        log_zh: String(err),
        log_en: String(err),
        level: "error",
      });
      renderApp(false);
    }
  }

  async function beginUninstall() {
    if (state.uninstalling || !state.uninstallInfo?.install_dir) return;

    if (needsUninstallElevation()) {
      showToast("需要管理员权限才能卸载系统级安装，正在请求 UAC 授权...");
      try {
        await Bridge.requestUninstallElevation(state.uninstallInfo.install_dir, state.removeDataDir);
        await Bridge.closeWindow();
      } catch (err) {
        showToast("用户取消了 UAC 提权");
      }
      return;
    }

    state.step = 2;
    state.uninstalling = true;
    state.uninstallDone = false;
    state.uninstallError = null;
    state.installProgress = 0;
    state.installStageZh = "正在初始化卸载流程...";
    state.installStageEn = "Starting uninstallation...";
    state.installLogs = [];
    renderApp(true);

    try {
      await Bridge.startUninstall(
        state.uninstallInfo.install_dir,
        state.removeDataDir,
        appendProgressLog
      );
      state.uninstallDone = true;
      state.uninstalling = false;
      renderFooter();
      setTimeout(() => {
        if (state.mode === "uninstall" && state.step === 2 && state.uninstallDone) {
          state.step = 3;
          renderApp(true);
        }
      }, 650);
    } catch (err) {
      state.uninstalling = false;
      state.uninstallError = String(err);
      appendProgressLog({
        percent: state.installProgress,
        stage_zh: "卸载失败",
        stage_en: "Uninstallation failed",
        time: new Date().toTimeString().slice(0, 8),
        log_zh: String(err),
        log_en: String(err),
        level: "error",
      });
      renderApp(false);
    }
  }

  async function goToStep(targetStep) {
    if (state.mode === "uninstall") {
      if (state.uninstalling) return;
      if (targetStep < 1 || targetStep > 3) return;
      if (targetStep === 3 && !state.uninstallDone) return;
      const changed = state.step !== targetStep;
      state.step = targetStep;
      renderApp(changed);
      return;
    }
    if (state.installing) return;
    if (targetStep < 1 || targetStep > 7) return;
    if (state.step === 1 && !state.licenseAgreed && targetStep > 1) return;
    if (targetStep === 5 && !hasOptionalComponents()) {
      targetStep = state.step < 5 ? 6 : 4;
    }
    if (state.step === 4 && targetStep > 4) {
      const cfgErr = validateConfigDir(state.dataDir);
      if (cfgErr) {
        updateConfigDirValidationInPlace();
        showToast(cfgErr);
        return;
      }
      if (state.diskInfo && !state.diskInfo.valid) {
        showToast(pickText(state.diskInfo.error_zh, state.diskInfo.error_en) || "空间不足");
        return;
      }
    }
    if (targetStep === 6 && !state.installDone) {
      if (!state.diskInfo || state.diskInfo.path !== state.installDir) {
        await refreshDiskInfo(false);
      }
      const cfgErr = validateConfigDir(state.dataDir);
      if (cfgErr) {
        showToast(cfgErr);
        return;
      }
      if (state.diskInfo && !state.diskInfo.valid) {
        showToast(pickText(state.diskInfo.error_zh, state.diskInfo.error_en) || "空间不足");
        return;
      }
    }

    const changed = state.step !== targetStep;
    state.step = targetStep;

    try {
      if (targetStep === 2 && (state.envItems.length === 0 || state.envCheckedDir !== state.installDir)) {
        renderApp(changed);
        await rerunEnvCheck();
        return;
      }
      if (targetStep === 4) {
        renderApp(changed);
        await refreshDiskInfo(false);
        return;
      }
      if (targetStep === 6 && !state.installDone) {
        renderApp(changed);
        await beginInstall();
        return;
      }
      renderApp(changed);
    } catch (err) {
      showToast(String(err));
    }
  }

  function openLicenseModal() {
    const m = document.getElementById("licenseModal");
    if (m) {
      m.classList.remove("hidden");
      m.classList.add("flex");
    }
  }

  function closeLicenseModal() {
    const m = document.getElementById("licenseModal");
    if (m) {
      m.classList.add("hidden");
      m.classList.remove("flex");
    }
  }

  async function handleAction(el, event) {
    const action = el.dataset.action;
    switch (action) {
      case "go-step": {
        const target = Number(el.dataset.step);
        if (!Number.isNaN(target)) await goToStep(target);
        break;
      }
      case "toggle-theme":
        applyTheme(!state.darkMode);
        break;
      case "toggle-language":
        I18n.lang = isZh() ? "en" : "zh-CN";
        document.documentElement.lang = I18n.lang;
        renderStaticI18n();
        renderBranding();
        renderApp(false);
        break;
      case "minimize":
        await Bridge.minimizeWindow();
        break;
      case "close":
        if (!state.installing && !state.uninstalling) await Bridge.closeWindow();
        break;
      case "open-license":
        event.preventDefault();
        openLicenseModal();
        break;
      case "close-license":
        closeLicenseModal();
        break;
      case "accept-license":
        state.licenseAgreed = true;
        closeLicenseModal();
        renderFooter();
        showToast("已同意软件许可协议");
        break;
      case "rerun-env":
        await rerunEnvCheck();
        break;
      case "browse-install-dir": {
        if (state.pickingFolder) return;
        state.pickingFolder = true;
        try {
          const chosen = await Bridge.pickFolder(state.installDir);
          if (chosen) {
            state.installDir = chosen;
            state.customInstallDir = true;
            renderApp(false);
            await refreshDiskInfo(false);
            showToast("已更新安装目录");
          }
        } finally {
          state.pickingFolder = false;
        }
        break;
      }
      case "browse-data-dir": {
        if (state.pickingFolder) return;
        state.pickingFolder = true;
        try {
          const chosen = await Bridge.pickFolder(state.dataDir);
          if (chosen) {
            state.dataDir = chosen;
            state.customDataDir = true;
            renderApp(false);
            showToast("已更新配置目录");
          }
        } finally {
          state.pickingFolder = false;
        }
        break;
      }
      case "set-scope": {
        const scope = el.dataset.scope;
        if (scope === "current_user" || scope === "all_users") {
          state.installScope = scope;
          const b = state.bootstrap;
          if (b) {
            if (!state.customInstallDir) {
              state.installDir = scope === "all_users" ? b.default_all_users_install_dir : b.default_user_install_dir;
            }
            if (!state.customDataDir) {
              state.dataDir = scope === "all_users" ? b.default_all_users_data_dir : b.default_user_data_dir;
            }
          }
          await refreshDiskInfo();
          renderApp(false);
        }
        break;
      }
      case "retry-install":
        await beginInstall();
        break;
      case "start-uninstall":
      case "retry-uninstall":
        await beginUninstall();
        break;
      case "launch-and-close":
        showToast("正在启动应用...");
        await Bridge.launchApp(
          state.receipt?.install_dir || state.installDir,
          state.receipt?.data_dir || state.dataDir
        );
        await Bridge.closeWindow();
        break;
    }
  }

  async function handleChange(el) {
    const kind = el.dataset.change;
    if (el.type === "checkbox" && el.parentElement && el.parentElement.classList.contains("shadcn-checkbox")) {
      el.parentElement.dataset.state = el.checked ? "checked" : "unchecked";
    }
    switch (kind) {
      case "toggle-license":
        state.licenseAgreed = el.checked;
        renderFooter();
        break;
      case "install-dir-input":
        state.installDir = el.value.trim();
        state.customInstallDir = true;
        await refreshDiskInfo(false);
        break;
      case "data-dir-input":
        state.dataDir = el.value.trim();
        state.customDataDir = true;
        updateConfigDirValidationInPlace();
        break;
      case "toggle-component": {
        const compId = el.dataset.component;
        if (compId) {
          state.selectedComponents[compId] = el.checked;
          renderApp(false);
        }
        break;
      }
      case "toggle-option": {
        const optKey = el.dataset.option;
        if (optKey) {
          state.options[optKey] = el.checked;
          renderApp(false);
        }
        break;
      }
      case "toggle-remove-data":
        state.removeDataDir = el.checked;
        break;
    }
  }

  function setupDelegatedListeners() {
    document.addEventListener("click", (event) => {
      const target = event.target.closest("[data-action]");
      if (target) {
        if (target.disabled) return;
        handleAction(target, event).catch((err) => showToast(String(err)));
        return;
      }
      const modal = document.getElementById("licenseModal");
      if (modal && event.target === modal) {
        closeLicenseModal();
      }
    });

    document.addEventListener("change", (event) => {
      const target = event.target.closest("[data-change]");
      if (!target) return;
      handleChange(target).catch((err) => showToast(String(err)));
    });

    let inputTimer = null;
    document.addEventListener("input", (event) => {
      const target = event.target.closest("[data-change]");
      if (!target) return;
      const kind = target.dataset.change;
      if (kind === "install-dir-input") {
        state.installDir = target.value.trim();
        state.customInstallDir = true;
        if (inputTimer) clearTimeout(inputTimer);
        inputTimer = setTimeout(() => {
          refreshDiskInfo(false).catch((err) => showToast(String(err)));
        }, 220);
      } else if (kind === "data-dir-input") {
        state.dataDir = target.value.trim();
        state.customDataDir = true;
        updateConfigDirValidationInPlace();
      }
    });
  }

  async function init() {
    if (window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches) {
      applyTheme(true);
    }

    const info = await Bridge.getBootstrapInfo();
    state.bootstrap = info;
    state.mode = info.mode === "uninstall" ? "uninstall" : "install";

    if (state.mode === "uninstall") {
      state.uninstallInfo = info.uninstall_info || null;
      state.removeDataDir = Boolean(info.uninstall_info?.auto_remove_data);
      const appName = info.branding?.app_name || "CodeAgent";
      document.title = isZh() ? `${appName} 卸载程序` : `${appName} Uninstaller`;
      renderStaticI18n();
      renderBranding();
      if (info.uninstall_info?.auto_confirm && info.uninstall_info?.receipt_found) {
        await beginUninstall();
        return;
      }
      renderApp(true);
      return;
    }

    if (info.previous_install && !info.auto_resume_options) {
      const prev = info.previous_install;
      state.previousInstall = prev;
      state.isUpgrade = true;
      state.installScope = prev.scope === "all_users" ? "all_users" : "current_user";
      const defInst = state.installScope === "all_users"
        ? info.default_all_users_install_dir
        : info.default_user_install_dir;
      const defData = state.installScope === "all_users"
        ? info.default_all_users_data_dir
        : info.default_user_data_dir;
      state.installDir = info.initial_install_dir || prev.install_dir || defInst;
      state.dataDir = info.initial_data_dir || prev.data_dir || defData;
      state.customInstallDir = Boolean(
        info.initial_install_dir ||
        (prev.install_dir && prev.install_dir.toLowerCase() !== defInst.toLowerCase())
      );
      state.customDataDir = Boolean(
        info.initial_data_dir ||
        (prev.data_dir && prev.data_dir.toLowerCase() !== defData.toLowerCase())
      );

      for (const comp of info.components || []) {
        state.selectedComponents[comp.id] = Boolean(
          comp.required || (Array.isArray(prev.components) && prev.components.includes(comp.id))
        );
      }

      state.options.desktopShortcut = Boolean(prev.desktop_shortcut);
      state.options.addToPath = Boolean(prev.add_to_path);
    } else {
      state.installDir = info.initial_install_dir || info.default_user_install_dir;
      state.dataDir = info.initial_data_dir || info.default_user_data_dir;

      for (const comp of info.components || []) {
        state.selectedComponents[comp.id] = Boolean(comp.required || comp.default_selected);
      }
    }

    renderStaticI18n();
    renderBranding();

    if (info.auto_resume_options) {
      const o = info.auto_resume_options;
      state.installDir = o.install_dir;
      state.dataDir = o.data_dir;
      state.installScope = o.scope;
      state.options.desktopShortcut = o.desktop_shortcut;
      state.options.addToPath = o.add_to_path;
      for (const comp of info.components || []) {
        state.selectedComponents[comp.id] = comp.required || o.selected_components.includes(comp.id);
      }
      state.step = 6;
      renderApp(true);
      await beginInstall();
      return;
    }

    renderApp(true);
  }

  document.addEventListener("DOMContentLoaded", () => {
    setupDelegatedListeners();
    init().catch((err) => {
      console.error("Installer UI init error:", err);
      showToast(String(err));
    });
  });
})();
