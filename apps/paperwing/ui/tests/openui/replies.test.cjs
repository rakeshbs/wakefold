const { before, after, test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const { chromium, webkit } = require("playwright-core");

const source = path.resolve(__dirname, "../../src/servers/openui");
const read = file => readFileSync(path.join(source, file), "utf8");
let html = read("reply.html").replaceAll("__NONCE__", "fixture");
for (const [token, file] of Object.entries({
  __OPENUI_RUNTIME__: "vendor/openui-bundle.min.js",
  __OPENUI_STYLES__: "vendor/openui-styles.css",
  __CHART_SCRIPT__: "charts.js",
  __CHOICES_SCRIPT__: "choices.js",
  __REPLY_SCRIPT__: "reply.js",
})) html = html.replace(token, () => read(file));

let browser;
before(async () => {
  browser = process.env.WEBKIT ? await webkit.launch({ executablePath: process.env.PLAYWRIGHT_WEBKIT_EXECUTABLE_PATH })
    : await chromium.launch({ executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH });
});
after(async () => { await browser?.close(); });

async function openCard(t, lines, saved, streaming = false) {
  const page = await browser.newPage({ viewport: { width: 800, height: 1000 } });
  t.after(() => page.close());
  page.setDefaultTimeout(4000);
  await page.addInitScript(() => {
    window.messages = [];
    window.ipc = { postMessage: text => window.messages.push(JSON.parse(text)) };
  });
  await page.route("http://fixture.test/", route => route.fulfill({ contentType: "text/html", body: html }));
  await page.goto("http://fixture.test/");
  await page.evaluate(([program, choices, draft]) => window.setPaperwingReply(program, 1, false, draft, choices),
    [lines.join("\n"), saved, streaming]);
  return page;
}
const lastMessage = (page, type) => page.evaluate(type => window.messages.filter(m => m.type === type).at(-1), type);

async function dragText(page, locator) {
  const { x, y, width, height } = await locator.evaluate(element => {
    const range = document.createRange();
    range.selectNodeContents(element);
    return range.getBoundingClientRect().toJSON();
  });
  await page.mouse.move(x + 1, y + height / 2);
  await page.mouse.down();
  await page.mouse.move(x + width - 1, y + height / 2, { steps: 8 });
  await page.mouse.up();
}

test("Ctrl+C copies reply text, action labels and field selections without activating controls", async t => {
  const page = await openCard(t, [
    'root = Card([text, form])',
    'text = TextContent("Trip to Zürich")',
    'form = Form("notes", Buttons([Button("Send notes", @ToAssistant("Done"))]), [FormControl("Notes", Input("notes","Notes"))])',
  ]);
  // Observe the view's copy event without replacing the system clipboard.
  await page.evaluate(() => {
    window.copies = [];
    document.addEventListener("copy", event => {
      event.preventDefault();
      const field = document.activeElement;
      window.copies.push(field instanceof HTMLInputElement
        ? field.value.slice(field.selectionStart, field.selectionEnd) : getSelection().toString());
    });
  });
  await dragText(page, page.getByText("Trip to Zürich", { exact: true }));
  await page.keyboard.press("Control+c");
  await page.keyboard.press("Meta+c");
  assert.deepEqual(await page.evaluate(() => window.copies), ["Trip to Zürich", "Trip to Zürich"]);
  const send = page.getByRole("button", { name: "Send notes" });
  await dragText(page, send);
  await page.keyboard.press("Control+c");
  assert.equal(await page.evaluate(() => window.copies[2]), "Send notes");
  assert.equal(await lastMessage(page, "follow_up"), undefined);
  const notes = page.getByRole("textbox", { name: "Notes" });
  await notes.fill("Travel notes");
  await notes.evaluate(input => input.setSelectionRange(0, 6));
  await page.keyboard.press("Control+c");
  assert.equal(await page.evaluate(() => window.copies[3]), "Travel");
  await send.click();
  assert.ok(await lastMessage(page, "follow_up"));
});

test("a selection follows its category and series across scenario reordering", async t => {
  const page = await openCard(t, [
    'root = Card([chart, buttons])',
    '$scenario = "base"',
    'chart = BarChart($scenario == "base" ? ["Delhi","Kerala"] : ["Kerala","Delhi"], [annual])',
    'annual = $scenario == "base" ? Series("Annual", [60,20]) : Series("Annual", [18,55])',
    'buttons = Buttons([Button("Switch", @Set($scenario, "alt"))])',
  ]);
  await page.locator(".openui-bar-chart-bar").first().click();
  await page.getByRole("button", { name: "Switch" }).click();
  await page.getByRole("button", { name: "Ask about this" }).click();
  const { point } = await lastMessage(page, "ask_about_point");
  assert.deepEqual([point.label, point.series, point.value], ["Delhi", "Annual", 55]);
});

test("horizontal chart tables and exports label categories and measurements", async t => {
  const page = await openCard(t, [
    'root = Card([chart])',
    'chart = HorizontalBarChart(["Delhi","Kerala"], [Series("Annual",[60,20])], "grouped", "PM2.5 (µg/m³)", "State (2024)")',
  ]);
  await page.locator(".reply-chart-data summary").click();
  const table = page.getByRole("table", { name: "PM2.5 (µg/m³)" });
  assert.deepEqual(await table.locator("thead th").allTextContents(), ["State (2024)", "Annual · PM2.5 (µg/m³)"]);
  await page.getByRole("button", {name: "Export CSV"}).click();
  assert.equal((await lastMessage(page, "export_csv")).csv,
    '"State (2024)","Annual · PM2.5 (µg/m³)"\r\n"Delhi",60\r\n"Kerala",20\r\n');
});

test("clicking mixed-sign horizontal stacks identifies the actual segment", async t => {
  const page = await openCard(t, [
    'root = Card([chart])',
    'chart = HorizontalBarChart(["A","B"], [Series("One",[-2,5]),Series("Two",[7,-3]),Series("Three",[4,0])], "stacked")',
  ]);
  const rows = page.locator(".openui-horizontal-bar-chart-row");
  async function verify(row, index, expected) {
    await rows.nth(row).locator(".openui-horizontal-bar-chart-bar").nth(index).click();
    await page.getByRole("button", {name: "Ask about this"}).click();
    const {point} = await lastMessage(page, "ask_about_point");
    assert.deepEqual([point.label, point.series, point.value], expected);
  }
  await verify(0, 0, ["A","Two",7]);
  await verify(0, 1, ["A","Three",4]);
  await verify(0, 2, ["A","One",-2]);
  await verify(1, 2, ["B","Two",-3]);
  await page.locator(".openui-chart-legend-item").filter({hasText:"Two"}).click();
  await verify(0, 0, ["A","Three",4]);
});

test("scenario dropdown drives the forecast after reopening and respects new options and reset", async t => {
  const program = [
    'root = Card([form, summary])', '$scenario = "base"',
    'form = Form("forecast", Buttons([Button("Continue", @ToAssistant("Continue"))]), [field])',
    'field = FormControl("Scenario", select)',
    'select = Select("scenario", [SelectItem("base","Base"), SelectItem("high","High")], "Choose", null, $scenario)',
    'summary = TextContent($scenario == "high" ? "High forecast" : "Base forecast")',
  ];
  const page = await openCard(t, program);
  await page.getByRole("combobox").click();
  await page.getByRole("option", {name:"High"}).click();
  await page.getByText("High forecast", {exact:true}).waitFor();
  const {choices} = await lastMessage(page, "remember_choices");
  const reopened = await openCard(t, program, choices);
  await reopened.getByText("High forecast", {exact:true}).waitFor();
  assert.match(await reopened.getByRole("combobox").innerText(), /High/);
  await reopened.getByRole("button", {name:"Reset choices"}).click();
  await reopened.getByText("Base forecast", {exact:true}).waitFor();
  assert.match(await reopened.getByRole("combobox").innerText(), /Base/);
  const revised = await openCard(t, program.map(line => line.replace('SelectItem("high","High")', 'SelectItem("low","Low")')), choices);
  await revised.getByText("Base forecast", {exact:true}).waitFor();
  assert.match(await revised.getByRole("combobox").innerText(), /Base/);
});

test("the draft identifies the chart, period, section, and active scenario", async t => {
  const page = await openCard(t, [
    'root = Card([heading, north, south, controls, form])',
    'heading = CardHeader("Air pollution", "March 2024–February 2025")',
    '$scenario = "base"',
    'north = SectionBlock([SectionItem("north","North shop",[northPlot])])',
    'south = SectionBlock([SectionItem("south","South shop",[southPlot])])',
    'northPlot = BarChart(["May"], [Series("Annual", [10])], null, "Month", "PM2.5")',
    'southPlot = BarChart(["May"], [Series("Annual", [10])], null, "Month", "PM2.5")',
    'controls = Buttons([Button("Conservative", @Set($scenario,"conservative"))])',
    'form = Form("notes", Buttons([Button("Done", @ToAssistant("Done"))]), [FormControl("Notes", Input("notes","Notes"))])',
  ]);
  await page.getByRole("textbox", {name:"Notes"}).fill("Private unsent note");
  for (const [index, [title, id, scenario]] of [
    ["North shop","northPlot","base"], ["South shop","southPlot","conservative"],
  ].entries()) {
    const section = page.getByRole("button", {name:title});
    assert.equal(await section.getAttribute("aria-expanded"), "true");
    if (index === 1) await page.getByRole("button", {name:"Conservative", exact:true}).click();
    const plot = page.locator(".openui-foldable-section-item").filter({has:section});
    await plot.locator(".openui-bar-chart-bar").click();
    await plot.getByRole("button", {name:"Ask about this"}).click();
    const {point} = await lastMessage(page, "ask_about_point");
    assert.deepEqual([point.chart_id, point.label, point.series, point.value], [id, "May", "Annual", 10]);
    assert.deepEqual(point.headings, ["Air pollution", "March 2024–February 2025", title]);
    assert.deepEqual(point.choices, ["scenario = " + scenario]);
    assert.doesNotMatch(JSON.stringify(point), /Private unsent note/);
  }
});

test("OpenUI sections are open while streaming and stay independently collapsible", async t => {
  const first = [
    'root = Card([shops])',
    'shops = SectionBlock([north])',
    'north = SectionItem("north", "North shop", [TextContent("North sales")])',
  ];
  const full = [...first];
  full[1] = 'shops = SectionBlock([north, south])';
  full.push('south = SectionItem("south", "South shop", [TextContent("South sales")])');
  const page = await openCard(t, first, undefined, true);
  const north = page.locator(".openui-foldable-section-trigger").filter({hasText: "North shop"});
  const south = page.locator(".openui-foldable-section-trigger").filter({hasText: "South shop"});
  await north.waitFor();
  assert.equal(await north.evaluate(el => el.inert), true);
  await dragText(page, page.getByText("North sales", { exact: true }));
  assert.equal(await page.evaluate(() => getSelection().toString()), "North sales");
  assert.equal(await north.getAttribute("aria-expanded"), "true");
  await page.evaluate(program => window.setPaperwingReply(program, 2, false, true), full.join("\n"));
  await south.waitFor();
  assert.equal(await north.getAttribute("aria-expanded"), "true");
  assert.equal(await south.getAttribute("aria-expanded"), "true");
  await page.evaluate(program => window.setPaperwingReply(program, 3, false, false), full.join("\n"));
  await page.getByRole("button", {name: "North shop", expanded: true}).click();
  assert.equal(await north.getAttribute("aria-expanded"), "false");
  assert.equal(await south.getAttribute("aria-expanded"), "true");
  await page.getByRole("button", {name: "South shop", expanded: true}).press("Enter");
  assert.equal(await south.getAttribute("aria-expanded"), "false");
  await page.getByRole("button", {name: "North shop", expanded: false}).click();
  assert.equal(await north.getAttribute("aria-expanded"), "true");
  assert.equal(await south.getAttribute("aria-expanded"), "false");
});

test("a restored dropdown identifies the scenario in chart questions after reset and reopen", async t => {
  const program = [
    'root = Card([chart, form])', '$rate = "base"',
    'chart = BarChart(["Dec"], [Series("Balance", $rate == "high" ? [9] : [3])])',
    'form = Form("forecast", Buttons([Button("Done", @ToAssistant("Done"))]), [field])',
    'field = FormControl("Scenario", ratePicker)',
    'ratePicker = Select("rate", [SelectItem("base","Base"), SelectItem("high","High growth")], null, null, $rate)',
  ];
  const page = await openCard(t, program, {selects: {ratePicker: "high"}});
  await page.getByRole("combobox").getByText("High growth").waitFor();
  for (const [expected, value] of [["High growth", 9], ["Base", 3]]) {
    await page.locator(".openui-bar-chart-bar").click();
    await page.getByRole("button", { name: "Ask about this" }).click();
    const {point} = await lastMessage(page, "ask_about_point");
    assert.equal(point.value, value);
    assert.deepEqual(point.choices, ["rate = " + expected]);
    if (value === 9) await page.getByRole("button", {name: "Reset choices"}).click();
  }
});

test("the built-in dropdown chart example renders and keeps the series name across scenarios", async t => {
  const skill = readFileSync(path.resolve(__dirname, "../../../daemon/skills/openui/SKILL.md"), "utf8");
  const example = skill.match(/For a chart controlled by a dropdown:\s+```text\n([\s\S]*?)\n```/)?.[1];
  assert.ok(example);
  const page = await openCard(t, example.split("\n"));
  const table = page.getByRole("table", {name: "Units"});
  await page.getByText("View data", {exact: true}).click();
  assert.deepEqual(await table.locator("thead th").allTextContents(), ["Month", "Inventory"]);
  assert.deepEqual(await table.locator("td").allTextContents(), ["10", "20", "30"]);
  await page.getByRole("combobox").click();
  await page.getByRole("option", {name: "High demand"}).click();
  await table.getByRole("button", {name: "Dec, Inventory, 36"}).waitFor();
  assert.deepEqual(await table.locator("td").allTextContents(), ["12", "24", "36"]);
  assert.equal(await lastMessage(page, "unavailable"), undefined);
});
