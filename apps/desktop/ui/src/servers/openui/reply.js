(() => {
  const { React, createRoot, Renderer } = window.__OpenUI;
  const { ChartActions } = window.PaperwingCharts;
  const { ChoiceActions, empty, hasChoices, scenarioInitialState, chartChoices, library } = window.PaperwingChoices;
  const reply = document.getElementById("reply");
  const root = createRoot(reply);
  const post = (message) => window.ipc.postMessage(JSON.stringify(message));
  let revision = 0;
  let mount = 0;
  let wasStreaming = false;

  // The embedded WebKit view receives keystrokes independently of GPUI.
  // Keep copying local to the view, including selections inside form fields.
  window.addEventListener("keydown", event => {
    if (!event.isTrusted || event.isComposing || event.altKey || event.shiftKey ||
        !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "c") return;
    const field = document.activeElement;
    if (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) {
      if (field.type === "password" || field.selectionStart === field.selectionEnd) return;
    } else {
      const selection = getSelection();
      if (!selection || selection.isCollapsed || !reply.contains(selection.anchorNode) ||
          !reply.contains(selection.focusNode)) return;
    }
    if (document.execCommand("copy")) event.preventDefault();
  }, true);

  // WebKit suppresses native selection on buttons even with user-select: text.
  let start;
  const dragged = e => start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > 3;
  reply.addEventListener("mousedown", event => {
    const { clientX: x, clientY: y } = event;
    start = {
      x, y,
      caret: event.target.closest("button, summary") && document.caretRangeFromPoint?.(x, y),
    };
  }, true);
  reply.addEventListener("mousemove", event => {
    if (!start?.caret || !(event.buttons & 1) || !dragged(event)) return;
    const end = document.caretRangeFromPoint(event.clientX, event.clientY);
    if (end && reply.contains(end.startContainer)) {
      getSelection().setBaseAndExtent(start.caret.startContainer, start.caret.startOffset,
        end.startContainer, end.startOffset);
    }
  }, true);
  reply.addEventListener("click", event => {
    if (event.detail && dragged(event) && !getSelection().isCollapsed) {
      event.preventDefault();
      event.stopPropagation();
    }
    start = undefined;
  }, true);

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

  function Reply({ program, currentRevision, animate, streaming, saved }) {
    // Keep a streaming draft read-only without making its prose unselectable.
    React.useLayoutEffect(() => {
      if (!streaming) return;
      const disableControls = () => {
        const controls = "button, input, select, textarea, a, summary, [tabindex], [role=button]";
        for (const element of reply.querySelectorAll(controls)) {
          if (element.inert) continue;
          element.inert = true;
          element.dataset.draftControl = "";
        }
      };
      disableControls();
      const observer = new MutationObserver(disableControls);
      observer.observe(reply, { childList: true, subtree: true });
      return () => {
        observer.disconnect();
        for (const element of reply.querySelectorAll("[data-draft-control]")) {
          element.inert = false;
          delete element.dataset.draftControl;
        }
      };
    }, [streaming]);
    React.useLayoutEffect(() => animate ? typeSections() : undefined, [animate]);
    const [, draw] = React.useReducer(count => count + 1, 0);
    const current = React.useRef(null);
    if (current.current?.revision !== currentRevision) {
      current.current = { revision: currentRevision, choices: saved, initial: saved, reset: 0 };
    }
    const settings = current.current;
    const store = (choices) => {
      settings.choices = choices;
      post({ type: "remember_choices", revision: currentRevision, choices });
      draw();
    };
    const controls = {
      streaming,
      choices: settings.choices,
      initial: settings.initial,
      remember: (group, values) => {
        if (streaming) return;
        const previous = settings.choices[group] ?? {};
        if (Object.entries(values).every(([key, value]) =>
          JSON.stringify(previous[key]) === JSON.stringify(value))) return;
        store({ ...settings.choices, [group]: { ...previous, ...values } });
      },
    };
    const initialState = streaming ? undefined : scenarioInitialState(program, settings.initial.variables);
    const chartActions = {
      streaming,
      exportCsv: csv => post({ type: "export_csv", revision: currentRevision, csv }),
      ask: point => {
        const defaults = settings.parsed?.stateDeclarations ?? {};
        const state = { ...defaults, ...initialState, ...settings.state };
        const choices = chartChoices(settings.parsed?.root, state, defaults, settings.choices);
        post({ type: "ask_about_point", revision: currentRevision, point: { ...point, choices } });
      },
    };
    const card = React.createElement(Renderer, {
      key: settings.reset,
      library,
      response: program,
      isStreaming: streaming,
      initialState,
      onParseResult: parsed => { settings.parsed = parsed; },
      onStateUpdate: state => { settings.state = state; },
      onAction: streaming ? undefined : followUp,
      onError: (errors) => {
        if (!streaming && errors.some((error) => error.severity !== "warning")) {
          post({ type: "unavailable", revision: currentRevision });
        }
      },
    });
    const reset = !streaming && hasChoices(settings.choices)
      ? React.createElement("button", {
        type: "button", className: "reply-reset-choices",
        onClick: () => {
          settings.reset++;
          settings.initial = empty();
          settings.state = undefined;
          store(settings.initial);
        },
      }, "Reset choices")
      : null;
    return React.createElement(ChoiceActions.Provider, { value: controls },
      React.createElement(ChartActions.Provider, { value: chartActions }, card), reset);
  }

  window.setPaperwingTheme = (theme) => { document.documentElement.dataset.openuiTheme = theme; };
  window.setPaperwingReply = (program, nextRevision, animate = false, streaming = false, saved = {}) => {
    if (!wasStreaming && !streaming) mount++;
    wasStreaming = streaming;
    revision = nextRevision;
    const currentRevision = revision;
    root.render(React.createElement(Reply, {
      key: mount,
      program,
      currentRevision,
      animate,
      streaming,
      saved: { ...empty(), ...saved },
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
