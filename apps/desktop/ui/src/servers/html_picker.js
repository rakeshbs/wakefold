// Installed at document start so selection can intercept ordinary page clicks.
function installWakefoldPicker(send) {
  let session, hovered, selected, outline, pin;
  const controls = 'a,button,input,select,textarea,label,summary,[role="button"],[role="link"]';
  const selectable = element => {
    if (!(element instanceof Element) || element === document.body || element === document.documentElement) return;
    return element.closest(controls) || element;
  };
  const clean = text => (text || '').replace(/\s+/g, ' ').trim();
  const unique = (selector, element) => {
    const matches = document.querySelectorAll(selector);
    return matches.length === 1 && matches[0] === element;
  };
  function describe(element) {
    const path = [];
    for (let node = element; node; node = node.parentElement) {
      if (node.id && unique('#' + CSS.escape(node.id), node)) {
        path.unshift('#' + CSS.escape(node.id));
        break;
      }
      const tag = CSS.escape(node.localName);
      let index = 1;
      for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
        if (sibling.localName === node.localName) index++;
      }
      path.unshift(node.parentElement ? tag + ':nth-of-type(' + index + ')' : tag);
    }
    const selector = path.join(' > ');
    if (selector.length > 600) return;
    const label = clean(element.getAttribute('aria-label') || element.labels?.[0]?.textContent ||
      element.getAttribute('alt') || element.getAttribute('title') || element.innerText || element.localName);
    return {selector, label: label.slice(0, 120), tag: element.localName.slice(0, 40)};
  }
  function box(element, overlay, style) {
    if (!element?.isConnected) {
      overlay?.remove();
      return;
    }
    const rect = element.getBoundingClientRect();
    if (!overlay) {
      overlay = document.createElement('div');
      overlay.setAttribute('aria-hidden', 'true');
      overlay.style.cssText = 'all:initial;position:fixed;z-index:2147483647;pointer-events:none;' +
        'box-sizing:border-box;border:2px ' + style + ' #a78bfa;border-radius:4px;';
    }
    if (!overlay.isConnected) document.documentElement.append(overlay);
    Object.assign(overlay.style, {left: rect.left + 'px', top: rect.top + 'px',
      width: rect.width + 'px', height: rect.height + 'px'});
    return overlay;
  }
  function paint() {
    outline = box(hovered === selected ? undefined : hovered, outline, 'dashed');
    pin = box(selected, pin, 'solid');
  }
  function select(element) {
    const target = element && describe(element);
    if (!target) return;
    selected = element;
    paint();
    send({type: 'review-target', session, target});
  }
  function consume(event) {
    event.preventDefault();
    event.stopImmediatePropagation();
  }
  addEventListener('pointermove', event => {
    if (!session) return;
    hovered = selectable(event.target);
    paint();
  }, true);
  addEventListener('pointerout', event => {
    if (!session || event.relatedTarget) return;
    hovered = undefined;
    paint();
  }, true);
  for (const name of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu']) {
    addEventListener(name, event => {
      if (!session) return;
      consume(event);
      const element = selectable(event.target);
      if (event.isTrusted && (name === 'click' ||
          (name === 'pointerdown' && event.button === 0 && element?.matches(':disabled')))) {
        select(element);
      }
    }, true);
  }
  addEventListener('keydown', event => {
    if (!session || !event.isTrusted) return;
    const element = selectable(event.target);
    if (element && (event.key === 'Enter' || event.key === ' ')) {
      consume(event);
      if (!event.repeat) select(element);
    }
  }, true);
  addEventListener('focusin', event => {
    if (!session) return;
    hovered = selectable(event.target);
    paint();
  }, true);
  for (const name of ['resize', 'scroll']) addEventListener(name, () => { if (session) paint(); }, true);
  return next => {
    if (session === next) return;
    session = next;
    hovered = selected = undefined;
    paint();
  };
}
