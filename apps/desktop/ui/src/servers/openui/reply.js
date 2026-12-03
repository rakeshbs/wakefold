(() => {
  const { React, createRoot, Renderer } = window.__OpenUI;
  const { ChartActions, library } = window.PaperwingCharts;
  const reply = document.getElementById("reply");
  const root = createRoot(reply);
  const post = (message) => window.ipc.postMessage(JSON.stringify(message));
  let revision = 0;
  let mount = 0;
  let wasStreaming = false;

  new ResizeObserver(() => {
    const height = Math.ceil(reply.getBoundingClientRect().height);
    if (height > 0) post({ type: "height", revision, height });
  }).observe(reply);

  window.addEventListener("wheel", (event) => {
    if (event.ctrlKey || Math.abs(event.deltaY) < Math.abs(event.deltaX)) return;
    if (event.target instanceof Element && event.target.closest("select, input[type=range]")) return;
    const scroll = event.target instanceof Element && event.target.closest(".reply-chart-data-scroll");
    if (scroll && (event.deltaY < 0 ? scroll.scrollTop > 0 :
      scroll.scrollTop + scroll.clientHeight < scroll.scrollHeight)) return;
    event.preventDefault();
    const factor = event.deltaMode === 1 ? 20 : event.deltaMode === 2 ? innerHeight : 1;
    post({ type: "scroll", delta: event.deltaY * factor });
  }, { passive: false });

  function followUp(event) {
    if (event.type !== "continue_conversation") return;
    const message = event.humanFriendlyMessage?.trim();
    if (!message) return;
    const details = [message];
    if (event.params?.context != null) {
      details.push("Reply context: " + JSON.stringify(event.params.context));
    }
    if (event.formState && Object.keys(event.formState).length) {
      const label = event.formName ? "Form values: " : "Reply values: ";
      details.push(label + JSON.stringify(event.formState));
    }
    post({ type: "follow_up", revision, message: details.join("\n\n") });
  }

  function typeSections() {
    const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");
    if (reducedMotion.matches || !window.Highlight || !CSS.highlights || !Intl.Segmenter) return;

    const selectors = [
      ".openui-header",
      ".openui-text-content-markdown",
      ".openui-step-content",
      ".openui-callout",
      ".openui-section-v2-header-trigger",
    ].join(", ");
    const segmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });
    const hidden = new Highlight();
    const sections = [];
    for (const element of reply.querySelectorAll(selectors)) {
      if (!element.getClientRects().length || element.parentElement?.closest(selectors)) continue;
      const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
      const points = [];
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        for (const { index } of segmenter.segment(node.data)) points.push([node, index]);
      }
      if (!points.length) continue;

      // Hide only the text's paint. Layout, formatting, and accessibility stay intact.
      const range = document.createRange();
      range.selectNodeContents(element);
      hidden.add(range);
      sections.push({ range, points, duration: Math.min(380, 100 + points.length * 3) });
    }
    if (!sections.length) return;

    CSS.highlights.set("paperwing-typing", hidden);
    const stagger = Math.min(55, 300 / Math.max(1, sections.length - 1));
    const start = performance.now();
    let frame;
    const clear = () => {
      cancelAnimationFrame(frame);
      CSS.highlights.delete("paperwing-typing");
    };
    const draw = (now) => {
      if (reducedMotion.matches) return clear();
      sections.forEach(({ range, points, duration }, index) => {
        if (!hidden.has(range)) return;
        const progress = Math.max(0, (now - start - index * stagger) / duration);
        if (progress >= 1) {
          hidden.delete(range);
        } else {
          const position = Math.floor(points.length * (1 - (1 - progress) ** 2));
          range.setStart(...points[Math.min(position, points.length - 1)]);
        }
      });
      if (hidden.size) frame = requestAnimationFrame(draw);
      else clear();
    };
    frame = requestAnimationFrame(draw);
    return clear;
  }

  function Reply({ program, currentRevision, animate, streaming }) {
    React.useLayoutEffect(() => animate ? typeSections() : undefined, [animate]);
    const chartActions = {
      streaming,
      exportCsv: csv => post({ type: "export_csv", revision: currentRevision, csv }),
      ask: point => post({ type: "ask_about_point", revision: currentRevision, point }),
    };
    return React.createElement(ChartActions.Provider, { value: chartActions }, React.createElement(Renderer, {
      library,
      response: program,
      isStreaming: streaming,
      onAction: streaming ? undefined : followUp,
      onError: (errors) => {
        if (!streaming && errors.some((error) => error.severity !== "warning")) {
          post({ type: "unavailable", revision: currentRevision });
        }
      },
    }));
  }

  window.setPaperwingTheme = (theme) => { document.documentElement.dataset.openuiTheme = theme; };
  window.setPaperwingReply = (program, nextRevision, animate = false, streaming = false) => {
    if (!wasStreaming && !streaming) mount++;
    wasStreaming = streaming;
    reply.inert = streaming;
    revision = nextRevision;
    const currentRevision = revision;
    root.render(React.createElement(Reply, {
      key: mount,
      program,
      currentRevision,
      animate,
      streaming,
    }));
    // A replacement can have the same height as the previous document.
    requestAnimationFrame(() => {
      if (revision !== currentRevision) return;
      const height = Math.ceil(reply.getBoundingClientRect().height);
      if (height > 0) post({ type: "height", revision, height });
    });
  };
  post({ type: "ready" });
})();
