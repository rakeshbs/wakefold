(() => {
  const { React, openuiChatLibrary } = window.__OpenUI;
  const { createElement: h, Fragment, useContext } = React;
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
        headers: [xLabel || labels[0] || "Category", ...series],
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
      headers: [xLabel || "Category", ...series.keys()],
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

  function ChartWithData({ name, original, args }) {
    const actions = useContext(ChartActions);
    const chart = h(original, args);
    if (!actions || actions.streaming) return chart;

    // Use the same evaluated props as the displayed chart. In particular,
    // changing a scenario updates the chart, values, and export together.
    const data = chartData(name, args.props);
    if (data.headers.length < 2 || !data.rows.some(row => row.slice(1).some(Number.isFinite))) {
      return chart;
    }
    return h(Fragment, null, chart,
      h("details", { className: "reply-chart-data" },
        h("summary", null, "View data"),
        h("div", { className: "reply-chart-data-scroll" },
          h("table", { "aria-label": args.props.yLabel || "Chart values" },
            h("thead", null, h("tr", null, data.headers.map((header, index) =>
              h("th", { key: index, scope: "col" }, header)
            ))),
            h("tbody", null, data.rows.map((row, index) =>
              h("tr", { key: index },
                h("th", { scope: "row" }, row[0]),
                ...row.slice(1).map((value, column) =>
                  h("td", { key: column, tabIndex: 0 }, value ?? "—")
                )
              )
            ))
          )
        ),
        h("button", { type: "button", onClick: () => actions.exportCsv(csv(data)) }, "Export CSV"),
      ),
    );
  }

  const components = { ...openuiChatLibrary.components };
  for (const name of chartNames) {
    const chart = components[name];
    if (chart) {
      components[name] = {
        ...chart,
        component: args => h(ChartWithData, { name, original: chart.component, args }),
      };
    }
  }
  window.PaperwingCharts = { ChartActions, library: { ...openuiChatLibrary, components } };
})();
