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
  await frame.locator("html > img").waitFor({ state: "attached" });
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
