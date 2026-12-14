const { before, after, test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const { chromium, webkit } = require("playwright-core");

const read = file => readFileSync(path.join(__dirname, "../../src/servers", file), "utf8");
const picker = read("html_picker.js");
const session = "c9e52719-a92e-47c0-8db9-6d6892ccd67e";
const colors = { text:"#202827", muted:"#536660", surface:"#ffffff",
  border:"#dae3dd", accent:"#1b6653", "on-accent":"#ffffff" };
const article = '<style>body{height:1200px}button{position:absolute;width:130px;height:48px}</style>' +
  '<button id="first" style="left:16px;top:20px">Headline</button>' +
  '<button id="last" style="right:16px;top:360px">Read more</button>';

let browser;
before(async () => {
  browser = process.env.WEBKIT ? await webkit.launch({ executablePath: process.env.PLAYWRIGHT_WEBKIT_EXECUTABLE_PATH })
    : await chromium.launch({ executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH });
});
after(async () => { await browser?.close(); });

async function open(t, width = 770, height = 440) {
  const page = await browser.newPage({ viewport: { width, height } });
  t.after(() => page.close());
  page.setDefaultTimeout(4000);
  await page.evaluate(() => {
    window.messages = [];
    window.ipc = { postMessage: text => window.messages.push(JSON.parse(text)) };
  });
  return page;
}
async function preview(t, width) {
  const page = await open(t, width);
  await page.setContent(read("html_viewer.html").replace("__PICKER__", () => picker)
    .replace("__DOCUMENT__", () => JSON.stringify([article, null])));
  await page.evaluate(id => window.setWakefoldReview(id, {}, false), session);
  const frame = page.frameLocator("iframe");
  await frame.locator("html > div > span > img:first-child").waitFor({ state: "attached" });
  return { page, frame };
}
const last = page => page.evaluate(() => window.messages.at(-1));

test("the editor fits beside or above a selection and follows it on scroll", async t => {
  for (const width of [770, 320]) {
    const { page, frame } = await preview(t, width);
    await frame.locator("#last").click();
    await page.waitForFunction(() => window.messages.length);
    const { bounds, selection, target } = await last(page);
    assert.equal(target.selector, "#last");
    const fits = b => b.left >= 0 && b.top >= 0 && b.left+b.width <= 1.001 && b.top+b.height <= 1.001;
    assert.ok(fits(bounds));
    if (width > 400) assert.ok((bounds.left+bounds.width)*width < width-146);
    else assert.ok((bounds.top+bounds.height)*440 < 360);
    await page.evaluate(([id, selection]) => window.setWakefoldReview(id, {}, false,
      {type:"resize", selection, height:230}), [session, selection]);
    await page.waitForFunction(() => window.messages.at(-1).bounds.height > .5);
    assert.ok(fits((await last(page)).bounds));
    await frame.locator("body").evaluate(() => scrollTo(0, 500));
    await page.waitForFunction(() => window.messages.at(-1).bounds === null);
    await frame.locator("body").evaluate(() => scrollTo(0, 140));
    await page.waitForFunction(() => window.messages.at(-1).bounds !== null);
    assert.ok(fits((await last(page)).bounds));
  }
});

test("the private form grows, shrinks and handles keyboard save and cancel", async t => {
  const page = await open(t, 292, 138);
  const config = { label:"Headline", colors, reduced:true };
  await page.setContent(read("review_dialog.html").replace("__DIALOG__", JSON.stringify(config)));
  const field = page.locator("textarea");
  await field.fill("Shorten this headline");
  const short = (await field.boundingBox()).height;
  await field.fill("One more line of notes.\n".repeat(14));
  const tall = (await field.boundingBox()).height;
  assert.ok(tall > short && tall <= 142);
  const resize = await page.evaluate(() => window.messages.filter(m => m.type === "resize").at(-1));
  assert.ok(resize.height > 138 && resize.height <= 260);
  await page.setViewportSize({ width:292, height:resize.height });
  await field.fill("Use sentence case");
  assert.equal((await field.boundingBox()).height, short);
  await field.press("Meta+Enter");
  assert.equal((await last(page)).type, "save");
  assert.equal((await last(page)).text, "Use sentence case");
  await field.press("Escape");
  assert.equal((await last(page)).type, "cancel");
});

test("numbered pins follow the page, reopen the target and leave with edit mode", async t => {
  const {page, frame} = await preview(t);
  await page.evaluate(id => window.setWakefoldReview(id, {}, false, null, ["#first", "#last"]), session);
  const first = frame.getByRole("button", {name:"Edit note 1"});
  const second = frame.getByRole("button", {name:"Edit note 2"});
  await first.waitFor();
  const before = (await second.boundingBox()).y;
  await frame.locator("body").evaluate(() => scrollTo(0, 100));
  await first.waitFor({ state:"detached" });
  assert.equal((await second.boundingBox()).y, before - 100);
  await second.press("Enter");
  await page.waitForFunction(() => window.messages.length);
  const {selection, target} = await last(page);
  assert.equal(target.selector, "#last");
  await second.waitFor({state:"detached"});
  await page.evaluate(([id, selection]) => window.setWakefoldReview(id, {}, false,
    {type:"clear", selection}), [session, selection]);
  await second.click();
  await page.waitForFunction(() => window.messages.at(-1).selection === 2);
  assert.equal((await last(page)).target.selector, "#last");
  await page.evaluate(id => window.setWakefoldReview(id, {}, false, null, ["#last"]), session);
  await page.evaluate(id => window.setWakefoldReview(id, {}, false, {type:"clear", selection:2}), session);
  await first.waitFor();
  await page.evaluate(() => window.setWakefoldReview(null));
  await first.waitFor({state:"detached"});
});

test("saved notes can be updated or removed inside the private editor", async t => {
  const page = await open(t, 292, 138);
  const note = "Use <em> for emphasis";
  const config = { label:"Headline", colors, note };
  await page.setContent(read("review_dialog.html").replace("__DIALOG__", JSON.stringify(config)));
  assert.equal(await page.locator("textarea").inputValue(), note);
  await page.getByText("Update note").click();
  assert.deepEqual(await last(page), {type:"save", text:note});
  await page.getByText("Remove").click();
  assert.equal((await last(page)).type, "remove");
});

test("Nori follows with the eyes, reads, nods in place and travels on the next selection", async t => {
  const {page, frame} = await preview(t);
  const nori = frame.locator("html > div:has(> span > img)");
  const eyes = nori.locator("img").last();
  const pose = () => nori.evaluate(el => el.style.transform);
  const gaze = () => eyes.evaluate(el => el.style.transform);
  const dock = await pose();
  await frame.locator("#first").hover();
  assert.equal(await pose(), dock);
  assert.match(await gaze(), /translate/);
  await frame.locator("#first").click();
  await page.waitForFunction(() => window.messages.length);
  const beside = await pose();
  assert.notEqual(beside, dock);
  const seen = await gaze();
  const command = type => page.evaluate(([id, type]) =>
    window.setWakefoldReview(id, null, false, {type, selection:1, saved:true}), [session, type]);
  await command("read");
  const lookingAtTarget = nori.locator('img:last-child[style*="' + seen + '"]');
  await lookingAtTarget.waitFor({state:"detached"});
  assert.notEqual(await gaze(), seen);
  await lookingAtTarget.waitFor({state:"attached"});
  await command("clear");
  await frame.locator("html > div[aria-hidden=true]:not(:has(img))").waitFor({state:"detached"});
  const after = await pose();
  assert.equal(after.split(" rotate")[0], beside.split(" rotate")[0]);
  assert.ok(await nori.evaluate(el => el.querySelector("span").getAnimations().length > 0));
  await frame.locator("#last").click();
  await page.waitForFunction(() => window.messages.at(-1).selection === 2);
  assert.notEqual(await pose(), after);
  await page.evaluate(() => window.setWakefoldReview(null));
  await nori.waitFor({state:"detached"});
});

test("reduced motion keeps selection and save instant", async t => {
  const {page, frame} = await preview(t);
  await page.evaluate(id => window.setWakefoldReview(id, {}, true), session);
  await frame.locator("#last").click();
  await page.waitForFunction(() => window.messages.length);
  const animations = () => frame.locator("html").evaluate(el => el.ownerDocument.getAnimations().length);
  assert.equal(await animations(), 0);
  await page.evaluate(id => window.setWakefoldReview(id, null, true, {type:"clear", selection:1, saved:true}), session);
  await frame.locator("html > div[aria-hidden=true]:not(:has(img))").waitFor({state:"detached"});
  assert.equal(await animations(), 0);
});

test("choosing a saved note in the bar reveals its offscreen target", async t => {
  const {page, frame} = await preview(t);
  await page.evaluate(id => window.setWakefoldReview(id, {}, false, null, ["#first"]), session);
  const pin = frame.getByRole("button", {name:"Edit note 1"});
  await pin.waitFor();
  await frame.locator("body").evaluate(() => scrollTo(0, 500));
  await pin.waitFor({state:"detached"});
  await page.evaluate(id => window.setWakefoldReview(id, null, false, {type:"locate", index:0}), session);
  await page.waitForFunction(() => window.messages.length);
  const {target, bounds} = await last(page);
  assert.equal(target.selector, "#first");
  assert.ok(bounds && bounds.top >= 0);
});

test("Nori waits in place while applying and releases the page until editing resumes", async t => {
  const { page, frame } = await preview(t);
  const nori = frame.locator("html > div:has(> span > img)");
  await frame.locator("#first").click();
  await page.waitForFunction(() => window.messages.length);
  const pose = () => nori.evaluate(el => el.style.transform.split(" rotate")[0]);
  const start = await pose();
  const pending = value => page.evaluate(([id, wait]) =>
    window.setWakefoldReview(id, {}, false, null, ["#first"], wait), [session, value]);
  await pending(true);
  await nori.locator('span[style*="rotate(-7deg)"]').waitFor({state:"attached"});
  assert.equal(await pose(), start);
  assert.equal(await frame.getByRole("button", {name:"Edit note 1"}).count(), 0);
  await frame.locator("#last").evaluate(el => el.onclick = () => el.textContent = "Opened");
  await frame.locator("#last").click();
  assert.equal(await frame.locator("#last").textContent(), "Opened");
  assert.equal(await page.evaluate(() => window.messages.length), 1);
  await pending(false);
  await frame.getByRole("button", {name:"Edit note 1"}).waitFor();
  await frame.locator("#last").click();
  await page.waitForFunction(() => window.messages.at(-1).selection === 2);
});

test("the editor leaves a nearby numbered pin readable and clickable", async t => {
  const {page, frame} = await preview(t);
  await frame.locator("#first").evaluate(button => {
    button.style.left = "200px";
    button.style.top = "300px";
  });
  await page.evaluate(id => window.setWakefoldReview(id, {}, false, null, ["#first"]), session);
  const pin = frame.getByRole("button", {name:"Edit note 1"});
  await pin.waitFor();
  await frame.locator("#last").click();
  await page.waitForFunction(() => window.messages.length);
  const { bounds } = await last(page);
  const box = await pin.boundingBox();
  assert.ok(box.x + box.width <= bounds.left * 770);
  await pin.click();
  await page.waitForFunction(() => window.messages.at(-1).selection === 2);
  assert.equal((await last(page)).target.selector, "#first");
});

test("live dashboards read local JSON and block remote resources", async t => {
  const page = await open(t);
  const requests = [];
  await page.route("https://example.invalid/**", route => {
    requests.push(route.request().url());
    return route.abort();
  });
  const source = '<output></output><script>(async () => {' +
    'const {total} = await (await fetch("./input.json")).json();' +
    'try { await fetch("https://example.invalid/data"); } catch {' +
    'document.querySelector("output").textContent = total; }' +
    '})();</script>';
  const payload = JSON.stringify([source, '{"total":850}', true]).replaceAll("<", "\\u003c");
  await page.setContent(read("html_viewer.html").replace("__PICKER__", () => picker)
    .replace("__DOCUMENT__", () => payload));
  await page.frameLocator("iframe").getByText("850").waitFor();
  assert.deepEqual(requests, []);
});
