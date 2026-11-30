// Installed at document start so selection can intercept ordinary page clicks.
function installWakefoldPicker(send) {
  let session, hovered, selected, outline, pin, nori, flight, destination;
  let portraits, facing = 'right';
  let selection = 0, reduced = false, pickedAt, lastBounds, layoutFrame = 0;
  let resizeObserver, pageObserver;
  const clamp = (n, lo, hi) => Math.max(lo, Math.min(n, hi));
  const transform = (x, y, angle = 0) => `translate3d(${x}px,${y}px,0) rotate(${angle}deg)`;
  function faceNori(direction) {
    facing = direction;
    const portrait = portraits?.[direction];
    if (nori && portrait && nori.src !== portrait) nori.src = portrait;
  }
  function placeNori(x, y, travel, size) {
    if (!nori) return;
    const from = !destination
      ? {left: -size, top: clamp(y + 40, 0, innerHeight - size)}
      : nori.getBoundingClientRect();
    nori.style.visibility = 'visible';
    nori.style.width = nori.style.height = size + 'px';
    if (destination?.x === x && destination?.y === y) return;
    destination = {x, y};
    flight?.cancel();
    nori.style.transform = transform(x, y);
    if (!travel || reduced || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const dx = x - from.left, dy = y - from.top;
    const distance = Math.hypot(dx, dy);
    // Start at the on-screen position even if the previous flight is still running.
    flight = nori.animate([
      {transform: transform(from.left, from.top)},
      {transform: transform(from.left + dx * .52, Math.max(0, from.top + dy * .52 - Math.min(48, distance * .2)), Math.sign(dx) * 9), offset: .5},
      {transform: transform(x, y)}
    ], {duration: clamp(220 + distance * .32, 250, 510), easing: 'cubic-bezier(.25,.65,.25,1)'});
  }
  function dockNori(travel) {
    faceNori('right');
    placeNori(9, Math.max(0, innerHeight - 53), travel, 44);
  }
  function position(travel) {
    if (!selected?.isConnected || innerWidth < 1 || innerHeight < 1) return null;
    const r = selected.getBoundingClientRect();
    if (r.bottom <= 0 || r.top >= innerHeight || r.right <= 0 || r.left >= innerWidth) return null;
    const width = Math.min(268, Math.max(1, innerWidth - 74));
    const height = Math.min(144, Math.max(1, innerHeight - 12));
    const size = Math.min(46, innerWidth * .16);
    const x = clamp(r.left + r.width * pickedAt.x, 0, innerWidth);
    const y = clamp(r.top + r.height * pickedAt.y, 0, innerHeight);
    const dialogOnLeft = x > innerWidth / 2;
    const blockWidth = width + size + 4;
    const left = clamp(x - (dialogOnLeft ? blockWidth - size / 2 : size / 2), 6, innerWidth - blockWidth - 6);
    const below = r.height < innerHeight / 2 ? r.bottom + 6 : y + 12;
    const above = r.height < innerHeight / 2 ? r.top - height - 6 : y - height - 12;
    const fitsBelow = below + height <= innerHeight - 6;
    const moreRoomBelow = innerHeight - below > above + height;
    const preferredTop = fitsBelow || (above < 6 && moreRoomBelow) ? below : above;
    const top = clamp(preferredTop, 6, innerHeight - height - 6);
    faceNori(dialogOnLeft ? 'left' : 'right');
    placeNori(dialogOnLeft ? left + width + 4 : left, top + 3, travel, size);
    return {left: (dialogOnLeft ? left : left + size + 4) / innerWidth, top: top / innerHeight,
      width: width / innerWidth, height: height / innerHeight};
  }
  function layout() {
    layoutFrame = 0;
    if (!session) return;
    paint();
    if (!selected) { dockNori(false); return; }
    const bounds = position(flight?.playState === 'running');
    if (!bounds) { nori.style.visibility = 'hidden'; destination = undefined; }
    const key = JSON.stringify(bounds);
    if (key !== lastBounds) {
      lastBounds = key;
      send({type: 'review-position', session, selection, bounds});
    }
  }
  function scheduleLayout() {
    if (session && !layoutFrame) layoutFrame = requestAnimationFrame(layout);
  }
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
  function select(element, event) {
    const target = element && describe(element);
    if (!target) return;
    if (selected) resizeObserver.unobserve(selected);
    selected = element;
    resizeObserver.observe(element);
    const rect = element.getBoundingClientRect();
    pickedAt = event.detail || event.type === 'pointerdown'
      ? {x: clamp((event.clientX - rect.left) / (rect.width || 1), 0, 1),
         y: clamp((event.clientY - rect.top) / (rect.height || 1), 0, 1)}
      : {x: .5, y: .5};
    selection++;
    paint();
    const bounds = position(true);
    lastBounds = JSON.stringify(bounds);
    send({type: 'review-target', session, selection, target, bounds});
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
        select(element, event);
      }
    }, true);
  }
  addEventListener('keydown', event => {
    if (!session || !event.isTrusted) return;
    const element = selectable(event.target);
    if (element && (event.key === 'Enter' || event.key === ' ')) {
      consume(event);
      if (!event.repeat) select(element, event);
    }
  }, true);
  addEventListener('focusin', event => {
    if (!session) return;
    hovered = selectable(event.target);
    paint();
  }, true);
  for (const name of ['resize', 'scroll']) addEventListener(name, scheduleLayout, true);
  return (next, nextPortraits, reduce, clear) => {
    portraits = nextPortraits;
    reduced = reduce;
    if (session === next) {
      if (selected && clear === selection) {
        resizeObserver.unobserve(selected);
        hovered = selected = undefined;
        paint();
        dockNori(true);
      } else {
        faceNori(facing);
      }
      return;
    }
    session = next;
    resizeObserver?.disconnect();
    pageObserver?.disconnect();
    cancelAnimationFrame(layoutFrame);
    layoutFrame = 0;
    flight?.cancel();
    nori?.remove();
    nori = destination = hovered = selected = undefined;
    paint();
    if (!session) return;
    nori = document.createElement('img');
    nori.setAttribute('aria-hidden', 'true');
    nori.style.cssText = 'all:initial;position:fixed;left:0;top:0;z-index:2147483647;pointer-events:none;object-fit:contain;filter:drop-shadow(0 2px 2px #0003)';
    document.documentElement.append(nori);
    dockNori(true);
    resizeObserver = new ResizeObserver(scheduleLayout);
    resizeObserver.observe(document.documentElement);
    pageObserver = new MutationObserver(scheduleLayout);
    pageObserver.observe(document.documentElement, {subtree:true, childList:true});
  };
}
