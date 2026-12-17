"use strict";
// Events invalidate snapshots. Only a response for the currently selected
// session may replace the visible state. Reads coalesce, writes never retry.
const el = id => document.getElementById(id);
const show = (id, text = "") => { el(id).textContent = text; };
let active = null;
const api = "/api/v2/session";
const sessionPath = id => api + "/" + encodeURIComponent(id);

function disconnect(message) {
  if (active) {
    active.controller.abort();
    clearImages(active);
    clearTimeout(active.timer);
    active = null;
  }
  for (const id of ["messages", "sessions", "title", "scope", "progress", "live", "permissions", "error"]) show(id);
  el("code").value = "";
  el("draft").value = "";
  el("item-name").value = el("item-id").value = "";
  el("item-take").hidden = true;
  el("mode").disabled = false;
  show("item-summary");
  el("exit").hidden = el("shell").hidden = el("compose").hidden = true;
  el("login").hidden = false;
  show("state", message);
}
function report(c, text) {
  if (active === c) show("error", text);
}
async function request(c, path, body, stream = false) {
  const url = new URL(path, location.origin);
  url.searchParams.set("directory", c.directory);
  const headers = {Authorization: "Bearer " + c.token};
  const options = {headers, signal:c.controller.signal, cache:"no-store", redirect:"error", credentials:"omit"};
  if ((path === api + "/status" || path === "/api/v2/permission") && c.id) headers["X-CodeAgent-Run-Session"] = c.id;
  if (path.endsWith("/abort")) {
    if (!c.run) throw new Error("请先刷新任务状态");
    headers["X-CodeAgent-Expected-Run"] = c.run;
  }
  if (stream) headers.Accept = "text/event-stream";
  if (body !== undefined) {
    if (c.binding && c.binding.session_id === c.id &&
        (path.endsWith("/prompt_async") || path.endsWith("/abort") || path.endsWith("/reply"))) {
      headers["X-CodeAgent-Activation"] = c.binding.activation;
      if (path.endsWith("/prompt_async")) headers["Idempotency-Key"] = crypto.randomUUID();
    }
    headers["Content-Type"] = "application/json";
    headers["X-CodeAgent-CSRF"] = c.csrf;
    options.method = "POST";
    options.body = JSON.stringify(body);
  }
  const res = await fetch(url, options);
  if (active !== c) throw new Error("连接已更换");
  if (res.status === 401) {
    disconnect("授权已失效，请在本机重新取得连接码。");
    throw new Error("需要重新认证");
  }
  if ((res.status === 403 || res.status === 409) && headers["X-CodeAgent-Activation"]) {
    c.binding = null;
    el("mode").disabled = false;
    show("item-summary", "授权可能已更换，请重新查看工作项并核对进展。");
  }
  if (res.status === 403) {
    if (body === undefined) disconnect("当前授权失效或工作区不可访问，请重新授权。");
    throw new Error("当前授权不允许此操作");
  }
  if (res.status === 409 && path.endsWith("/reply")) throw new Error("另一端已处理该审批，请核对最新状态");
  if (!res.ok) throw new Error("请求未成功（HTTP " + res.status + "）");
  return res;
}
function approvals(c, id, rows) {
  const view = c.view;
  const box = el("permissions");
  box.replaceChildren();
  for (const row of rows) {
    if (!row.id || row.sessionID !== id || row.status !== "pending") continue;
    const card = document.createElement("section");
    const description = document.createElement("pre");
    description.textContent = JSON.stringify({
      操作: row.permission, 说明: row.title, 匹配范围: row.patterns, 参数: row.metadata
    }, null, 2);
    card.append(description);
    for (const [reply, label] of [["reject", "拒绝"], ["once", "仅允许一次"]]) {
      const button = document.createElement("button");
      button.textContent = label;
      button.disabled = c.deciding === row.id;
      button.onclick = async () => {
        if (active !== c || c.view !== view || c.deciding || !card.isConnected) return;
        c.deciding = row.id;
        for (const b of card.querySelectorAll("button")) b.disabled = true;
        try {
          await request(c, "/api/v2/permission/" + encodeURIComponent(row.id) + "/reply", {reply});
          if (active === c && c.view === view) card.remove();
        } catch (error) {
          if (active === c && c.view === view) {
            c.uncertain = true;
            report(c, error.message + "。未重发审批决定。");
          }
        } finally {
          c.deciding = null;
          if (active === c) invalidate(c);
        }
      };
      card.append(button);
    }
    box.append(card);
  }
}
function select(c, id) {
  if (active !== c || c.id === id) return;
  clearImages(c);
  if (c.id) c.drafts.set(c.id, el("draft").value);
  c.id = id;
  c.run = null;
  c.view = (c.view || 0) + 1;
  el("abort").disabled = true;
  el("draft").value = c.drafts.get(id) || "";
  el("mode").value = "queue";
  el("mode").disabled = c.binding?.session_id === id;
  el("compose").hidden = !id;
  show("messages"); show("progress"); show("live"); show("permissions");
  invalidate(c);
}
function list(c, items) {
  if (!Array.isArray(items)) throw new Error("无法读取会话列表");
  const nodes = [];
  for (const item of items) {
    if (!item.id) continue;
    const b = document.createElement("button");
    b.textContent = item.title || item.id;
    b.setAttribute("aria-current", String(item.id === c.id));
    if (item.id === c.id) show("title", b.textContent);
    b.onclick = () => select(c, item.id);
    nodes.push(b);
  }
  el("sessions").replaceChildren(...nodes);
  if (!nodes.length) show("sessions", "此工作区暂无会话");
  if (!items.some(s => s.id === c.id)) {
    select(c, "");
    show("title", "选择会话");
  }
}
function clearImages(c) {
  for (const url of c.images.values()) URL.revokeObjectURL(url);
  c.images.clear();
}
function picture(c, row, part) {
  const ref = /^session-media:\/\/([^/]+)\/image\/([a-z0-9_.-]+)$/i.exec(part.url || "");
  if (!ref || ref[1] !== c.id || ref[2] === "." || ref[2] === "..") return;
  const id = c.id, key = ref[2];
  const button = document.createElement("button");
  button.textContent = "查看图片 · " + (part.filename || key);
  const draw = url => {
    const image = document.createElement("img");
    image.alt = part.filename || "会话图片";
    image.src = url;
    button.replaceWith(image);
  };
  row.append(button);
  if (c.images.has(key)) return draw(c.images.get(key));
  button.onclick = async () => {
    if (active !== c || id !== c.id || c.downloading) return;
    c.downloading = true;
    button.disabled = true;
    try {
      const res = await request(c, sessionPath(id) + "/media/image/" + encodeURIComponent(key) + "/content");
      const length = Number(res.headers.get("content-length"));
      if (!(length > 0 && length <= 8 * 1024 * 1024)) {
        await res.body?.cancel();
        throw new Error("图片不可用或超过页面预览上限");
      }
      const data = await res.blob();
      if (active !== c || c.id !== id) return;
      if (c.images.size >= 4) {
        const first = c.images.keys().next().value;
        URL.revokeObjectURL(c.images.get(first));
        c.images.delete(first);
      }
      const url = URL.createObjectURL(data);
      c.images.set(key, url);
      if (button.isConnected) draw(url);
      else invalidate(c);
    } catch {
      report(c, "无法读取图片，请检查授权或重新选择。");
    } finally {
      c.downloading = false;
      button.disabled = false;
    }
  };
}
function history(c, items) {
  if (!Array.isArray(items)) throw new Error("无法读取会话历史");
  const nodes = [];
  for (const msg of items) {
    const row = document.createElement("div");
    const actor = document.createElement("strong");
    actor.textContent = msg.info?.role === "user" ? "用户" : "Agent";
    row.append(actor);
    for (const part of msg.parts || []) {
      if (part.type === "file") picture(c, row, part);
      let text = part.type === "text" ? part.text : "";
      if (part.type === "tool") {
        const state = part.state || {};
        text = [part.tool, state.status, state.title, state.error, state.output].filter(x => typeof x === "string").join("\n");
      }
      if (part.type === "file") text = part.filename || part.mime || "附件";
      if (!text) continue;
      const p = document.createElement("p");
      p.textContent = text;
      row.append(p);
    }
    nodes.push(row);
  }
  const target = el("messages");
  const following = target.scrollHeight - target.clientHeight - target.scrollTop < 45;
  target.replaceChildren(...nodes);
  if (following) target.scrollTop = target.scrollHeight;
}
function preview(run, progress, items) {
  const draft = progress?.run_id === run ? progress?.draft : null;
  if (!draft) return "";
  const visible = items.find(m => m.info?.id === draft.message_id);
  const lines = [];
  const text = draft.parts.map(part => part.text).join("");
  if (text && !visible) lines.push((draft.truncated ? "生成中，预览已截断" : "生成中") + "\n" + text);
  for (const tool of draft.tools) {
    lines.push(tool.name + (tool.finished ? " 已结束" : " 执行中") + " · " + tool.lines + " 行 · " + tool.bytes + " 字节");
  }
  return lines.join("\n");
}
function invalidate(c) {
  if (active !== c) return;
  c.dirty = true;
  if (c.busy) return;
  c.busy = true;
  c.timer = setTimeout(async () => {
    c.dirty = false;
    const id = c.id, view = c.view;
    try {
      const snapshot = path => request(c, path).then(r => r.json());
      const [sessions, messages, states, pending] = await Promise.all([
        snapshot(api), id ? snapshot(sessionPath(id) + "/message") : null, id ? request(c, api + "/status") : null,
        id ? snapshot("/api/v2/permission").catch(() => null) : null
      ]);
      const status = states && await states.json();
      const observed = states?.headers.get("x-codeagent-active-run");
      const progress = observed ? await snapshot(sessionPath(id) + "/progress").catch(() => null) : null;
      if (active !== c || c.view !== view) return;
      list(c, Array.isArray(sessions) ? sessions : sessions.data || sessions.items || sessions.sessions);
      if (id && c.id === id) {
        const items = Array.isArray(messages) ? messages : messages.data || messages.items || messages.messages;
        history(c, items);
        approvals(c, id, Array.isArray(pending) ? pending : []);
        c.run = observed;
        show("live", preview(observed, progress, items));
        el("abort").disabled = c.writing || !c.run;
        show("progress", (status.data || status)[id]?.type || "空闲");
      }
      if (!c.uncertain) report(c, "");
    } catch (error) {
      if (!c.uncertain) report(c, error.message + "。请核对工作区后刷新。");
    } finally {
      c.busy = false;
      if (c.dirty) invalidate(c);
    }
  }, 200);
}
async function subscribe(c) {
  let failures = 0;
  while (active === c) {
    try {
      const res = await request(c, "/api/v2/event", undefined, true);
      const reader = res.body.getReader();
      show("state", "已连接");
      invalidate(c);
      const decoder = new TextDecoder();
      let pending = "";
      try {
        while (active === c) {
          const part = await reader.read();
          if (part.done) break;
          pending += decoder.decode(part.value, {stream:true});
          if (pending.length > 2097152) throw new Error("帧过大");
          const frames = pending.split(/\r?\n\r?\n/);
          pending = frames.pop();
          for (const frame of frames) {
            if (!/^data:/m.test(frame)) continue;
            failures = 0;
            if (!/^event:\s*server\.(heartbeat|checkpoint)\s*$/m.test(frame)) invalidate(c);
          }
        }
      } finally { await reader.cancel().catch(() => {}); }
    } catch (error) {
      if (active !== c) return;
      report(c, error.message);
    }
    if (active !== c) return;
    if (++failures > 5) {
      show("state", "未连接，请检查内核并重新授权");
      report(c, "如已手动停机，请在终端重新打开 codeagent。重新授权前请保留未发送的内容。");
      return;
    }
    show("state", "正在重连并同步");
    await new Promise(resolve => setTimeout(resolve, Math.min(8000, 500 * 2 ** failures)));
  }
}
async function write(action) {
  const c = active;
  if (!c?.id || c.writing || (action === "abort" && !c.run)) return;
  const id = c.id, text = el("draft").value;
  if (action === "prompt_async" && !text.trim()) return;
  c.writing = true;
  el("submit").disabled = el("abort").disabled = true;
  try {
    await request(c, sessionPath(id) + "/" + action, action === "abort" ? {} : {queued:el("mode").value === "queue",parts:[{type:"text",text}]});
    if (active === c && action === "prompt_async") {
      if (c.id === id && el("draft").value === text) el("draft").value = "";
      if (c.drafts.get(id) === text) c.drafts.delete(id);
    }
    c.uncertain = false;
    report(c, "");
  } catch (error) {
    c.uncertain = true;
    report(c, error.message + "。请核对原会话的最新结果，页面没有重发。");
  } finally {
    c.writing = false;
    if (active === c) {
      el("submit").disabled = false;
      el("abort").disabled = true;
      invalidate(c);
    }
  }
}
el("pair").onsubmit = async event => {
  event.preventDefault();
  const [device_id, nonce] = el("code").value.trim().split("|");
  el("code").value = "";
  const directory = el("directory").value.trim();
  if (!device_id || !nonce || !directory) return show("error","请输入有效连接码和工作区");
  const button = el("pair").querySelector("button");
  button.disabled = true;
  try {
    const r = await fetch("/api/v1/auth/browser/redeem", {method:"POST", cache:"no-store", credentials:"omit",
      redirect:"error", headers:{"Content-Type":"application/json"}, body:JSON.stringify({device_id,nonce})});
    if (!r.ok) throw new Error();
    const grant = await r.json();
    const c = {directory,id:"",drafts:new Map(),images:new Map(),token:grant.token,csrf:grant.csrf_token,controller:new AbortController()};
    active = c;
    el("exit").hidden = el("shell").hidden = el("submit").disabled = false;
    el("abort").disabled = true;
    el("login").hidden = true;
    show("scope", directory); show("state","连接中"); show("error");
    subscribe(c);
  } catch { show("error","连接码无效、过期或后台不可用。请重新取得一次性连接码。"); }
  finally { button.disabled = false; }
};
el("exit").onclick = () => disconnect("已断开");
el("reload").onclick = () => { if (active) invalidate(active); };
el("compose").onsubmit = event => { event.preventDefault(); write("prompt_async"); };
el("abort").onclick = () => write("abort");

async function workItem(action) {
  const c = active;
  if (!c || c.working || c.writing) return;
  const id = el("item-id").value.trim();
  const title = el("item-name").value.trim();
  if (action === "create" && (!title || !c.id)) return report(c, "请先选择项目中的会话并填写工作目标。");
  if (action !== "create" && !/^[a-f0-9]{32}$/i.test(id)) return report(c, "请输入工作项编号。");
  if (action === "take" && (!c.preview || c.preview.id !== id)) return report(c, "请先查看工作项。");
  const path = "/api/v2/work-items" + (action === "create" ? "" : "/" + encodeURIComponent(id)) + (action === "take" ? "/takeover" : "");
  const body = action === "create" ? {title, source_session:c.id}
    : action === "take" ? {session_id:c.preview.session_id, revision:c.preview.revision} : undefined;
  c.working = true;
  el("item-take").hidden = true;
  report(c, "");
  try {
    const item = await (await request(c, path, body)).json();
    if (active !== c) return;
    c.preview = {id:item.id, session_id:item.session_id, revision:item.revision};
    el("item-id").value = item.id;
    if (body) {
      c.binding = {session_id:item.session_id, activation:item.activation, revision:item.revision};
      select(c, item.session_id);
      el("mode").value = "queue";
      el("mode").disabled = true;
      invalidate(c);
    } else {
      if (c.binding?.session_id === item.session_id && c.binding.revision !== item.revision) {
        c.binding = null;
        el("mode").disabled = false;
      }
      el("item-take").hidden = false;
    }
    const status = item.execution?.phase || "尚未提交";
    show("item-summary", item.title + " · 版本 " + item.revision + " · " + status + " · 会话 " + item.session_id +
      (body ? "。已取得操作权限，可向此会话发送指令。" : "。接手后，原客户端不能继续操作此工作项。"));
  } catch (e) {
    c.preview = null;
    report(c, e.message + "。请重新查看工作项，页面没有重发。");
  } finally {
    c.working = false;
  }
}
for (const action of ["create","show","take"]) {
  el("item-" + action).onclick = () => workItem(action);
}
el("item-id").oninput = () => { el("item-take").hidden = true; show("item-summary"); if (active) active.preview = null; };
