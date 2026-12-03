(() => {
  const { React, createRoot, Renderer, openuiChatLibrary } = window.__OpenUI;
  const reply = document.getElementById("reply");
  const root = createRoot(reply);
  const post = (message) => window.ipc.postMessage(JSON.stringify(message));
  let revision = 0;

  new ResizeObserver(() => {
    const height = Math.ceil(reply.getBoundingClientRect().height);
    if (height > 0) post({ type: "height", revision, height });
  }).observe(reply);

  window.addEventListener("wheel", (event) => {
    if (event.ctrlKey || Math.abs(event.deltaY) < Math.abs(event.deltaX)) return;
    if (event.target instanceof Element && event.target.closest("select, input[type=range]")) return;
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

  window.setPaperwingTheme = (theme) => { document.documentElement.dataset.openuiTheme = theme; };
  window.setPaperwingReply = (program, nextRevision) => {
    revision = nextRevision;
    const currentRevision = revision;
    root.render(React.createElement(Renderer, {
      key: currentRevision,
      library: openuiChatLibrary,
      response: program,
      onAction: followUp,
      onError: (errors) => {
        if (errors.some((error) => error.severity !== "warning")) {
          post({ type: "unavailable", revision: currentRevision });
        }
      },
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
