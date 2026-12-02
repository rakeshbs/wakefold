// Lay out at the document's page width, then scale the sheets to the panel.
// The Docs API supplies styles and breaks, with line layout measured here.
(() => {
  const main = document.querySelector('main');
  const sections = Array.from(main.querySelectorAll('.paged'));
  const laidOut = new WeakSet();

  function paginate(section) {
    const template = section.querySelector('.sheet');
    let content = template.firstElementChild;
    const style = getComputedStyle(template);
    const height = parseFloat(style.minHeight) - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
    const blocks = Array.from(content.children);
    content.replaceChildren();

    for (let start = 0; start < blocks.length;) {
      let end = start + 1;
      while (end < blocks.length && blocks[end - 1].hasAttribute('data-keep-with-next')
             && !blocks[end].hasAttribute('data-page-start')
             && !blocks[end - 1].hasAttribute('data-page-end')) end++;
      const forceBreak = blocks[start].hasAttribute('data-page-start')
        || blocks[start - 1]?.hasAttribute('data-page-end');
      const newPage = content.children.length > 0;
      const group = blocks.slice(start, end);
      content.append(...group);
      if (newPage && (forceBreak || content.offsetHeight > height)) {
        const page = template.cloneNode(false);
        content = template.firstElementChild.cloneNode(false);
        page.append(content);
        section.append(page);
        content.append(...group);
      }
      start = end;
    }
  }

  function layout() {
    const view = getComputedStyle(main);
    const available = main.clientWidth - parseFloat(view.paddingLeft) - parseFloat(view.paddingRight);
    if (available <= 0) return;
    for (const section of sections) {
      const width = section.querySelector('.sheet').offsetWidth;
      if (width <= 0) continue;
      if (!laidOut.has(section)) {
        paginate(section);
        laidOut.add(section);
      }
      section.style.setProperty('--preview-zoom', Math.min(1, available / width));
    }
  }

  new ResizeObserver(layout).observe(main);
  layout();
})();
