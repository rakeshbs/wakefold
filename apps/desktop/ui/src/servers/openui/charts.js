(() => {
  const { React, openuiChatLibrary } = window.__OpenUI;
  const { createElement: h, Fragment, useContext, useState } = React;
  const ChartActions = React.createContext(null);
  const chartNames = [
    "BarChart", "HorizontalBarChart", "LineChart", "AreaChart", "RadarChart",
    "PieChart", "RadialChart", "SingleStackedBarChart", "ScatterChart",
  ];
  const sliceCharts = new Set(["PieChart", "RadialChart", "SingleStackedBarChart"]);
  const array = value => Array.isArray(value) ? value : [];
  const propsOf = value => value?.props ?? value;
  const number = value => Number.isFinite(value) ? value : null;

  function chartData(name, props) {
    const { xLabel, yLabel } = props;
    const categoryAxis = name === "HorizontalBarChart" ? yLabel : xLabel;
    if (name === "ScatterChart") {
      const headers = ["Series", xLabel || "X", yLabel || "Y", "Size"];
      const rows = array(props.datasets).map(propsOf).flatMap(dataset =>
        array(dataset?.points).map(propsOf).filter(point =>
          Number.isFinite(point?.x) && Number.isFinite(point?.y)
        ).map(({ x, y, z }) => [dataset.name || "", x, y, number(z)])
      );
      if (!rows.some(row => row[3] !== null)) {
        headers.pop();
        for (const row of rows) row.pop();
      }
      return { headers, rows };
    }

    const labels = array(props.labels);
    if (sliceCharts.has(name)) {
      const values = array(props.values);
      const rows = values.length
        ? labels.map((label, index) => [label, number(values[index]) ?? 0])
        : labels.map(propsOf).filter(slice => typeof slice?.category === "string")
          .map(slice => [slice.category, number(slice.value)]);
      return { headers: ["Category", "Value"], rows };
    }

    const rawSeries = array(props.series);
    if (Array.isArray(rawSeries[0])) {
      const series = labels.slice(1);
      return {
        headers: [categoryAxis || labels[0] || "Category", ...series],
        rows: rawSeries.map(row => [
          String(row[0] ?? ""),
          ...series.map((_, index) => number(Number(row[index + 1])) ?? 0),
        ]),
      };
    }
    const series = new Map(rawSeries.map(propsOf)
      .filter(entry => typeof entry?.category === "string")
      .map(entry => [entry.category, array(entry.values)]));
    return {
      headers: [categoryAxis || "Category", ...series.keys()],
      rows: labels.map((label, index) => [
        label, ...Array.from(series.values(), (values) => number(values[index])),
      ]),
    };
  }

  function csv(data) {
    const escape = value => {
      if (value == null) return "";
      if (typeof value === "number") return String(value);
      return '"' + String(value).replaceAll('"', '""') + '"';
    };
    return [data.headers, ...data.rows].map(row => row.map(escape).join(",")).join("\r\n") + "\r\n";
  }

  function pointAtMark(name, variant, data, event) {
    const selector = {
      BarChart: ".openui-bar-chart-bar",
      HorizontalBarChart: ".openui-horizontal-bar-chart-bar",
      LineChart: ".openui-line-chart-dot",
    }[name];
    if (!selector) return null;
    const marks = [...event.currentTarget.querySelectorAll(selector)];
    const seriesCount = data.headers.length - 1;
    const direct = event.target.closest?.(selector);
    const index = marks.indexOf(direct);
    const matched = index >= 0 ? index : marks.findIndex(mark => {
      const bounds = mark.getBoundingClientRect();
      return bounds.width > 0 && bounds.height > 0 &&
        event.clientX >= bounds.left && event.clientX <= bounds.right &&
        event.clientY >= bounds.top && event.clientY <= bounds.bottom;
    });
    if (matched < 0) return null;
    if (name === "HorizontalBarChart" && variant === "stacked") {
      const mark = marks[matched];
      const group = mark.closest(".openui-horizontal-bar-chart-row");
      const groups = [...event.currentTarget.querySelectorAll(".openui-horizontal-bar-chart-row")];
      const row = groups.indexOf(group);
      if (row < 0 || groups.length !== data.rows.length) return null;
      const segments = [...group.querySelectorAll(selector)];
      const hidden = new Set([...event.currentTarget.querySelectorAll(".openui-chart-legend-item")]
        .filter(item => Number(item.style.opacity || 1) < 1)
        .map(item => item.querySelector(".openui-chart-legend-item-label")?.textContent));
      const columns = data.headers.map((_, index) => index)
        .filter(index => index > 0 && !hidden.has(data.headers[index]));
      if (columns.length !== segments.length) return null;
      // The horizontal renderer draws nonnegative segments first in each row.
      const ordered = [
        ...columns.filter(index => !(data.rows[row][index] < 0)),
        ...columns.filter(index => data.rows[row][index] < 0),
      ];
      return [row, ordered[segments.indexOf(mark)]];
    }
    if (marks.length !== data.rows.length * seriesCount) return null;
    // Grouped bars follow category order. Stacks and lines follow series order.
    const bySeries = name === "LineChart" || variant === "stacked" && name === "BarChart";
    return bySeries
      ? [matched % data.rows.length, 1 + Math.floor(matched / data.rows.length)]
      : [Math.floor(matched / seriesCount), 1 + matched % seriesCount];
  }

  function rowKey(name, row) {
    return name === "ScatterChart" ? JSON.stringify(row) : row[0];
  }

  function selectedCell(name, data, picked) {
    if (!picked) return null;
    const column = data.headers.indexOf(picked.header, 1);
    if (column < 1) return null;
    // An unchanged list also preserves the exact occurrence of a repeated label.
    const keys = data.rows.map(row => rowKey(name, row));
    if (keys.length === picked.keys.length && keys.every((key, i) => key === picked.keys[i])) {
      return [picked.row, column];
    }
    const key = picked.keys[picked.row];
    const row = keys.indexOf(key);
    if (row < 0 || keys.lastIndexOf(key) !== row || picked.keys.indexOf(key) !== picked.keys.lastIndexOf(key)) return null;
    return [row, column];
  }

  function chartPoint(name, props, data, selected) {
    if (!selected) return null;
    const [row, column] = selected;
    const values = data.rows[row];
    const value = values?.[column];
    if (!Number.isFinite(value)) return null;
    return {
      chart: name,
      label: name === "ScatterChart" ? String(values[1]) : String(values[0]),
      series: name === "ScatterChart" ? values[0] : data.headers[column],
      value,
      x_label: props.xLabel,
      y_label: name === "ScatterChart" ? data.headers[column] : props.yLabel,
    };
  }

  function chartLocation(element, statementId) {
    const headings = [];
    const add = text => { if (text?.trim()) headings.unshift(text.trim()); };
    const scope = '.openui-card, .openui-section-v2, .openui-foldable-section-content, [role="tabpanel"]';
    for (let parent = element.closest(scope); parent; parent = parent.parentElement?.closest(scope)) {
      const headers = [...parent.querySelectorAll(".openui-header")].filter(header =>
        header.closest(scope) === parent &&
        (header.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_FOLLOWING));
      const header = headers.at(-1);
      add(header?.querySelector(".openui-header-bottom")?.textContent);
      add(header?.querySelector(".openui-header-top-left")?.textContent);
      const label = parent.getAttribute("aria-labelledby");
      if (label) add(document.getElementById(label)?.textContent);
      if (parent.classList.contains("openui-section-v2")) {
        add(parent.querySelector(".openui-section-v2-header-trigger")?.textContent);
      }
    }
    const charts = [...document.querySelectorAll(".reply-chart")];
    return { chart_id: statementId || "Chart " + (charts.indexOf(element) + 1), headings };
  }

  function ChartWithData({ name, original, args }) {
    const actions = useContext(ChartActions);
    const [picked, setPicked] = useState(null);
    const plot = React.useRef(null);
    const chart = h(original, args);
    if (!actions || actions.streaming) return chart;

    // Use the same evaluated props as the displayed chart. In particular,
    // changing a scenario updates the chart, values, and export together.
    const data = chartData(name, args.props);
    if (data.headers.length < 2 || !data.rows.some(row => row.slice(1).some(Number.isFinite))) {
      return chart;
    }
    const horizontal = name === "HorizontalBarChart";
    const metric = horizontal ? args.props.xLabel : args.props.yLabel;
    const headers = horizontal && metric
      ? data.headers.map((header, index) => index && header !== metric ? [header, metric].filter(Boolean).join(" · ") : header)
      : data.headers;
    const selected = selectedCell(name, data, picked);
    const point = chartPoint(name, args.props, data, selected);
    const pick = ([row, column]) => setPicked({
      keys: data.rows.map(values => rowKey(name, values)), row, header: data.headers[column],
    });
    return h(Fragment, null,
      h("div", { ref: plot, className: "reply-chart", onClick: event => {
        const position = pointAtMark(name, args.props.variant, data, event);
        if (position) pick(position);
      } }, chart),
      point && h("div", { className: "reply-chart-selection" },
        h("span", { role: "status" }, [point.label, point.series, point.value].filter(v => v !== "").join(" · ")),
        h("button", { type: "button", onClick: () => actions.ask({ ...point, ...chartLocation(plot.current, args.statementId) }) }, "Ask about this"),
      ),
      h("details", { className: "reply-chart-data" },
        h("summary", null, "View data"),
        h("div", { className: "reply-chart-data-scroll" },
          h("table", { "aria-label": metric || "Chart values" },
            h("thead", null, h("tr", null, headers.map((header, index) =>
              h("th", { key: index, scope: "col" }, header)
            ))),
            h("tbody", null, data.rows.map((row, index) =>
              h("tr", { key: index },
                h("th", { scope: "row" }, row[0]),
                ...row.slice(1).map((value, column) =>
                  h("td", { key: column }, value == null ? "—" :
                    h("button", {
                      type: "button", className: "reply-chart-value",
                      "aria-label": [row[0], data.headers[column + 1], value].join(", "),
                      "aria-pressed": selected?.[0] === index && selected?.[1] === column + 1,
                      onClick: () => pick([index, column + 1]),
                    }, value))
                )
              )
            ))
          )
        ),
        h("button", { type: "button", onClick: () => actions.exportCsv(csv({ headers, rows: data.rows })) }, "Export CSV"),
      ),
    );
  }

  function lineWithSelectablePoints(original) {
    return function LineWithSelectablePoints(args) {
      const line = original(args);
      return line && React.cloneElement(line, { showDots: true });
    };
  }

  const components = { ...openuiChatLibrary.components };
  for (const name of chartNames) {
    const chart = components[name];
    if (chart) {
      const original = name === "LineChart" ? lineWithSelectablePoints(chart.component) : chart.component;
      components[name] = {
        ...chart,
        component: args => h(ChartWithData, { name, original, args }),
      };
    }
  }
  window.PaperwingCharts = { ChartActions, library: { ...openuiChatLibrary, components } };
})();
