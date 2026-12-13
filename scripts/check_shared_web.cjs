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
    await select("second test");
    assert.equal(await page.inputValue("#draft"),"");
    await page.setViewportSize({width:390,height:844});
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.click("#exit");
    assert.deepEqual(errors,[]);
    console.log("PASS Chromium, pairing, live SSE invalidation, drafts, intercepted send intents, expiry, reconnect and narrow viewport");
  } catch (err) {
    // Do not include Playwright action arguments or launcher output.
    console.error("FAIL", phase, err.name);
    process.exitCode = 1;
  } finally {
    await browser?.close();
    command("stop");
    fs.rmSync(root, {recursive:true, maxRetries:5});
  }
}
run().catch(() => { console.error("FAIL cleanup"); process.exitCode=1; });
