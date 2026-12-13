// Browser contract test. Requires Playwright, a local Chromium channel and
// a built codeagent. Pass a short, writable temporary parent on Windows.
const {chromium} = require("playwright");
const {execFileSync} = require("node:child_process");
const fs = require("node:fs"), path = require("node:path");
const assert = require("node:assert/strict");
const exe = fs.realpathSync(process.argv[2]);
const root = fs.mkdtempSync(path.join(fs.realpathSync(process.argv[3]), "web-"));
const work = path.join(root, "project");
const dir = path.join(root, "state");
fs.mkdirSync(work);
const env = {...process.env, CODEAGENT3_CONFIG_DIR:dir};
function command(...args) {
  return execFileSync(exe, [...args,"--data-dir",dir], {
    cwd:work, env, windowsHide:true, stdio:["ignore","pipe","pipe"], timeout:90000, encoding:"utf8"
  });
}
const connect = () => JSON.parse(command("resident-connect"));
async function run() {
  let browser;
  let phase = "start";
  try {
    let owner = connect();
    const origin = new URL("http://" + owner.address);
    assert.equal(origin.hostname, "127.0.0.1");
    const post = async (pathname, body) => {
      const url = new URL(pathname, origin);
      url.searchParams.set("directory", work);
      const r = await fetch(url, {method:"POST", redirect:"error",
        headers:{"Authorization":"Bearer " + owner.token,"Content-Type":"application/json"},
        body:JSON.stringify(body)});
      if (!r.ok) throw Error("http " + r.status);
      return r.json();
    };
    const start = await post("/api/v2/web/start", {});
    assert.equal(start.displayUrl, origin.origin + "/web");
    phase = "launch";
    browser = await chromium.launch({channel:process.env.BROWSER_CHANNEL || "chrome",headless:true});
    const page = await browser.newPage({viewport:{width:1152,height:760}});
    page.setDefaultTimeout(18000);
    const errors = [];
    page.on("pageerror", () => errors.push("page script error"));
    page.on("response", r => {
      if (!r.ok() && r.url().startsWith(origin.origin))
        console.log("http", r.status(), new URL(r.url()).pathname.split("/").slice(0,4).join("/"));
    });
    await page.goto(start.displayUrl);
    async function pair() {
      await page.fill("#directory", work);
      await page.fill("#code", command("host","web-code").trim());
      await page.click("#pair button");
      await page.locator("#shell").waitFor({state:"visible"});
    }
    phase = "pair";
    await pair();
    phase = "initial read";
    await page.getByText("此工作区暂无会话", {exact:true}).waitFor();
    phase = "live change";
    for (const title of ["first test", "second test"]) {
      await post("/api/v2/session",{title});
      await page.locator("#sessions").getByText(title, {exact:true}).waitFor();
    }
    const select = title => page.locator("#sessions").getByText(title,{exact:true}).click();
    phase = "switch";
    await select("first test");
    await page.fill("#draft","keep separate");
    await select("second test");
    assert.equal(await page.inputValue("#draft"),"");
    await select("first test");
    assert.equal(await page.inputValue("#draft"),"keep separate");
    let managed;
    if (process.argv.includes("--work-items")) {
      phase = "paired work-item handoff";
      managed = await checkLocalWorkItems(page, owner, origin, post);
      await select("first test");
      assert.equal(await page.inputValue("#draft"),"keep separate");
    }
    // Only the write path is intercepted: the temporary host has no provider.
    // A failed transport after clicking Send must leave the draft alone and
    // must never cause a second POST. Verify both queue intents on the wire.
    phase = "ambiguous submission";
    const attempts = [];
    await page.route("**/prompt_async?*", async route => {
      const req = route.request();
      attempts.push({queued:req.postDataJSON().queued, proof:!!req.headers()["x-codeagent-csrf"]});
      await route.abort("connectionreset");
    });
    for (const mode of ["queue", "steer"]) {
      await page.selectOption("#mode", mode);
      await page.click("#submit");
      await page.locator("#error").filter({hasText:"页面没有重发"}).waitFor();
      await Promise.all([
        page.waitForResponse(r => new URL(r.url()).pathname.endsWith("/message")),
        page.click("#reload"),
      ]);
      assert.equal(await page.inputValue("#draft"), "keep separate");
    }
    assert.deepEqual(attempts, [{queued:true,proof:true}, {queued:false,proof:true}]);
    phase = "restart";
    command("host","restart");
    const next = connect();
    assert.equal(next.address, owner.address);
    owner = next;
    await page.locator("#login").waitFor({state:"visible",timeout:35000});
    assert.equal(await page.locator("#sessions").textContent(),"");
    phase = "pair again";
    await pair();
    if (managed) {
      phase = "resume work-item binding after restart";
      const path = "/api/v2/work-items/" + managed.id;
      const read = await fetch(new URL(path,origin),{headers:{Authorization:"Bearer " + owner.token}});
      assert.equal(read.status,200);
      const item = await read.json();
      assert.equal(item.session_id, managed.session_id);
      assert.equal(item.revision, managed.revision);
      assert.ok(!Object.hasOwn(item,"activation"));
      const rebound = await post(path + "/takeover",{session_id:item.session_id,revision:item.revision});
      assert.equal(rebound.session_id, item.session_id);
      assert.equal(rebound.revision, item.revision + 1);
      assert.ok(rebound.activation);
      console.log("PASS restart preserves WorkItem and requires explicit fresh handoff");
    }
    await select("second test");
    assert.equal(await page.inputValue("#draft"),"");
    await page.setViewportSize({width:390,height:844});
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.click("#exit");
    assert.deepEqual(errors,[]);
    console.log("PASS Chromium, pairing, live SSE invalidation, drafts, intercepted send intents, expiry, reconnect and narrow viewport");
  } catch (err) {
    // Do not include Playwright action arguments or launcher output.
    const line = err.stack?.match(/check_shared_web\.cjs:(\d+)/)?.[1];
    const status = Number.isInteger(err.actual) ? err.actual : null;
    console.error("FAIL", phase, err.name, "line", line, "status", status);
    process.exitCode = 1;
  } finally {
    await browser?.close();
    command("stop");
    fs.rmSync(root, {recursive:true, maxRetries:5});
  }
}
run().catch(() => { console.error("FAIL cleanup"); process.exitCode=1; });

async function checkLocalWorkItems(page, owner, origin, post) {
  const device = async (pathname, body, activation, method = body ? "POST" : "GET") => {
    const url = new URL(pathname,origin);
    url.searchParams.set("directory",work);
    const headers = {Authorization:"Bearer " + owner.token};
    if (body) headers["Content-Type"] = "application/json";
    if (activation) {
      headers["X-CodeAgent-Activation"] = activation;
      headers["Idempotency-Key"] = "stale-client-test";
    }
    return fetch(url,{method,headers,body:body && JSON.stringify(body),redirect:"error"});
  };
  const source = await post("/api/v2/session",{title:"work item source"});
  const first = await post("/api/v2/work-items",{title:"paired handoff",source_session:source.id});
  assert.ok(first.activation && first.session_id && first.id);
  assert.notEqual(first.session_id,source.id);
  const path = "/api/v2/work-items/" + first.id;
  const fresh = await (await device(path)).json();
  assert.ok(!Object.hasOwn(fresh,"activation"));
  await page.fill("#item-id",first.id);
  await page.click("#item-show");
  await page.locator("#item-take").waitFor({state:"visible"});
  const [take] = await Promise.all([
    page.waitForResponse(r => new URL(r.url()).pathname === path + "/takeover"),
    page.click("#item-take")
  ]);
  assert.equal(take.status(),200);
  const second = await take.json();
  assert.equal(second.session_id,first.session_id);
  assert.equal(second.revision,first.revision + 1);
  assert.ok(second.activation && second.activation !== first.activation);
  await page.locator("#item-summary").filter({hasText:"已取得操作权限"}).waitFor();
  assert.equal(await page.locator("#mode").isDisabled(),true);
  const visible = await page.locator("body").innerText();
  assert.ok(!visible.includes(second.activation) && !visible.includes(first.activation));
  for (const [verb,payload] of [["abort",{}],["prompt_async",{parts:[{type:"text",text:"must not run"}],queued:true}]]) {
    const denied = await device("/api/v2/session/" + first.session_id + "/" + verb,payload,first.activation);
    console.log("stale",verb,denied.status);
    assert.ok([403,409].includes(denied.status),"old credential refused for " + verb + ": " + denied.status);
  }
  for (const version of ["v1", "v2"]) {
    const denied = await device("/api/" + version + "/session/" + first.session_id,undefined,first.activation,"DELETE");
    console.log("stale archive",version,denied.status);
    assert.ok([403,409].includes(denied.status),"old credential refused for archive " + version + ": " + denied.status);
  }
  const bare = await device("/api/v2/session/" + first.session_id + "/abort",{});
  assert.equal(bare.status,403);
  console.log("PASS Web takeover, hidden activation, stale abort/prompt/archive refused");
  const results = await Promise.all(Array.from({length:8},()=>
    device(path + "/takeover",{revision:second.revision,session_id:second.session_id})));
  console.log("contender status",results.map(r=>r.status).join(","));
  assert.equal(results.filter(r=>r.status===200).length,1);
  assert.equal(results.filter(r=>r.status===409).length,7);
  const current = await (await device(path)).json();
  assert.equal(current.session_id,first.session_id);
  assert.equal(current.revision,second.revision+1);
  assert.ok(!Object.hasOwn(current,"activation"));
  let attempts=0;
  const observe = request => { if (new URL(request.url()).pathname.endsWith("/prompt_async")) attempts++; };
  page.on("request",observe);
  await page.fill("#draft","work item stale draft");
  await page.click("#submit");
  await page.locator("#error").filter({hasText:"页面没有重发"}).waitFor();
  assert.equal(await page.inputValue("#draft"),"work item stale draft");
  assert.equal(attempts,1);
  page.off("request",observe);
  console.log("PASS paired device to Web handoff, redaction, old-device abort/prompt/v1+v2 archive refusal, 8-way CAS and stale Web no-retry");
  return current;
}
