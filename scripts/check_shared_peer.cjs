// Paired browser peer for check_shared_execution.py. All secrets stay on stdin.
const { chromium } = require("playwright");
const { createInterface } = require("node:readline");
const assert = require("node:assert/strict");

async function run() {
  const browser = await chromium.launch({ channel: process.env.BROWSER_CHANNEL || "chrome", headless:true });
  const input = createInterface({ input: process.stdin });
  const pages = new Map();
  let phase = "init";
  try {
    for await (const line of input) {
      const { op, name, origin, directory, code, title, text } = JSON.parse(line);
      phase = op;
      console.error("stage", name, op);
      if (op === "close") break;
      if (!pages.has(name)) {
        const page = await browser.newPage();
        page.setDefaultTimeout(15000);
        pages.set(name,page);
        assert.equal(new URL(origin).hostname, "127.0.0.1");
        await page.goto(origin + "/web");
      }
      const page = pages.get(name);
      if (op === "pair") {
        await page.locator("#login").waitFor({state:"visible",timeout:35000});
        assert.equal(await page.locator("#sessions").textContent(),"");
        await page.fill("#directory", directory);
        await page.fill("#code", code);
        await page.click("#pair button");
        await page.locator("#shell").waitFor({state:"visible"});
        await page.locator("#sessions").getByText(title, {exact:true}).click();
      } else if (op === "reload") {
        await page.reload();
      } else if (op === "live") {
        await page.waitForFunction(expected => document.getElementById("live").textContent === "生成中\n" + expected, text);
      } else if (op === "idle") {
        await page.waitForFunction(() => !document.getElementById("live").textContent);
      } else if (op === "approval") {
        await page.locator("#permissions").getByText("仅允许一次",{exact:true}).waitFor();
      } else if (op === "allow") {
        const [res] = await Promise.all([
          page.waitForResponse(r=>new URL(r.url()).pathname.endsWith("/reply")),
          page.locator("#permissions").getByText("仅允许一次",{exact:true}).click()
        ]);
        assert.equal(res.status(),200);
        assert.ok(res.request().headers()["x-codeagent-csrf"]);
      } else if (op === "tool") {
        await page.waitForFunction(name=>document.getElementById("live").textContent.includes(name+" 执行中"), text);
      } else if (op === "steer") {
        await page.fill("#draft",text);
        await page.selectOption("#mode","steer");
        const [res] = await Promise.all([
          page.waitForResponse(r=>new URL(r.url()).pathname.endsWith("/prompt_async")),
          page.click("#submit")
        ]);
        console.error("steer status",res.status());
        assert.equal(res.status(),202);
        assert.equal((await res.json()).status,"queued");
      } else if (op === "cancel") {
        const [res] = await Promise.all([
          page.waitForResponse(r=>new URL(r.url()).pathname.endsWith("/abort")),
          page.click("#abort")
        ]);
        assert.equal(res.status(),200);
        assert.ok(res.request().headers()["x-codeagent-expected-run"]);
      } else if (op === "observe") {
        await page.locator("#messages").getByText(text,{exact:true}).waitFor();
        assert.equal(await page.locator("#messages").getByText(text,{exact:true}).count(),1);
      } else {
        throw Error("unknown step");
      }
      console.log("ok");
    }
  } catch (e) {
    console.error("browser stage", phase, e.name);
    process.exitCode = 1;
  } finally {
    input.close();
    await browser.close();
  }
}

run().catch(() => { process.exitCode=1; });
