// Installed at document start so selection can intercept ordinary page clicks.
function installWakefoldPicker(send) {
  let session, hovered, selected, outline, pin, nori, flight, destination;
  let portraits, facing = 'right';
  let selection = 0, reduced = false, pickedAt, lastBounds, layoutFrame = 0;
  let resizeObserver, pageObserver, editorHeight;
  const clamp = (n, lo, hi) => Math.max(lo, Math.min(n, hi));
  const transform = (x, y, angle = 0) => `translate3d(${x}px,${y}px,0) rotate(${angle}deg)`;
  const easeOutBack = t => {
    const back = 1.70158;
    const remaining = t - 1;
    return 1 + remaining ** 2 * ((back + 1) * remaining + back);
  };
  function faceNori(direction) {
    facing = direction;
    const portrait = portraits?.[direction];
    if (nori && portrait && nori.src !== portrait) nori.src = portrait;
  }
  function placeNori(x, y, travel, size) {
    if (!nori) return;
    nori.style.visibility = 'visible';
    nori.style.width = nori.style.height = size + 'px';
    if (destination?.x === x && destination?.y === y) return;
    const animate = travel && !reduced && !matchMedia('(prefers-reduced-motion: reduce)').matches;
    // Retarget from the rendered transform, including any bank from the previous flight.
    const current = animate && destination ? new DOMMatrixReadOnly(getComputedStyle(nori).transform) : null;
    destination = {x, y};
    flight?.cancel();
    flight = undefined;
    nori.style.transform = transform(x, y);
    if (!animate) return;
    const fromX = current?.m41 ?? -size;
    const fromY = current?.m42 ?? clamp(y + 40, 0, innerHeight - size);
    const fromAngle = current ? Math.atan2(current.m12, current.m11) * 180 / Math.PI : 0;
    const dx = x - fromX, dy = y - fromY;
    const distance = Math.hypot(dx, dy);
    // The standard curve overshoots by 10%; keep long flights to about 18 px of overshoot.
    const overshootScale = Math.min(1, 18 / (.1 * distance));
    const lift = Math.min(42, distance * .18);
    const bank = Math.sign(dx) * 9;
    const minX = Math.min(0, fromX, x), maxX = Math.max(innerWidth - size, fromX, x);
    const minY = Math.min(0, fromY, y), maxY = Math.max(innerHeight - size, fromY, y);
    // Bake the arc into the keyframes so the back easing follows the direction of travel.
    const steps = 24;
    const frames = [{transform: transform(fromX, fromY, fromAngle)}];
    for (let step = 1; step < steps; step++) {
      const progress = easeOutBack(step / steps);
      const approach = Math.min(1, progress);
      const along = approach + Math.max(0, progress - 1) * overshootScale;
      const arc = Math.sin(Math.PI * approach) ** 2;
      const left = clamp(fromX + dx * along, minX, maxX);
      const top = clamp(fromY + dy * along - lift * arc, minY, maxY);
      frames.push({transform: transform(left, top, fromAngle * (1 - approach) + bank * arc)});
    }
    frames.push({transform: transform(x, y)});
    flight = nori.animate(frames, {duration: clamp(220 + distance * .32, 250, 510)});
  }
  function dockNori(travel) {
    faceNori('right');
    placeNori(9, Math.max(0, innerHeight - 53), travel, 44);
  }
  function position(travel) {
    if (!selected?.isConnected || innerWidth < 1 || innerHeight < 1) return null;
    const r = selected.getBoundingClientRect();
    if (r.bottom <= 0 || r.top >= innerHeight || r.right <= 0 || r.left >= innerWidth) return null;
    const pad = 7, gap = 9;
    const size = Math.min(44, innerWidth * .15);
    const width = Math.min(292, Math.max(1, innerWidth - 2 * pad - size - 3));
    const height = Math.min(editorHeight, Math.max(1, innerHeight - 2 * pad));
    const blockWidth = width + size + 3;
    const x = clamp(r.left + r.width * pickedAt.x, 0, innerWidth);
    const y = clamp(r.top + r.height * pickedAt.y, 0, innerHeight);
    const fitX = left => clamp(left, pad, innerWidth - pad - blockWidth);
    const fitY = top => clamp(top, pad, innerHeight - pad - height);
    // Keep the whole group (including Nori) outside the target. When
    // the target fills the viewport, protect the point the person picked.
    const right = innerWidth - r.right, below = innerHeight - r.bottom;
    const horizontal = Math.max(right, r.left) >= blockWidth + gap + pad;
    const vertical = Math.max(below, r.top) >= height + gap + pad;
    const dialogOnLeft = horizontal ? r.left > right : x > innerWidth / 2;
    const left = horizontal
      ? fitX(dialogOnLeft ? r.left - gap - blockWidth : r.right + gap)
      : fitX(x - (dialogOnLeft ? blockWidth - size / 2 : size / 2));
    const top = horizontal ? fitY(y - 24)
      : vertical ? fitY(below >= height + gap + pad ? r.bottom + gap : r.top - gap - height)
      : fitY(y < innerHeight / 2 ? y + gap : y - gap - height);
    faceNori(dialogOnLeft ? 'left' : 'right');
    placeNori(dialogOnLeft ? left + width + 4 : left, top + 3, travel, size);
    return {left: (dialogOnLeft ? left : left + size + 3) / innerWidth, top: top / innerHeight,
      width: width / innerWidth, height: height / innerHeight};
  }
  function layout() {
    layoutFrame = 0;
    if (!session) return;
    paint();
    positionPins();
    if (!selected) { dockNori(false); return; }
    const bounds = position(flight?.playState === 'running');
    if (!bounds) {
      nori.style.visibility = 'hidden';
      flight?.cancel();
      flight = destination = undefined;
    }
    const key = JSON.stringify(bounds);
    if (key !== lastBounds) {
      lastBounds = key;
      send({type: 'review-position', session, selection, bounds});
    }
  }
  function scheduleLayout() {
    if (session && !layoutFrame) layoutFrame = requestAnimationFrame(layout);
  }
  // Only selectors cross into the artifact. The trusted editor owns the notes.
  let pins = [];
  function setPins(selectors) {
    for (const {button} of pins) button.remove();
    pins = selectors.map((selector, index) => {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = String(index + 1);
      button.setAttribute('aria-label', 'Edit note ' + (index + 1));
      button.style.cssText = 'all:initial;position:fixed;z-index:2147483647;display:grid;place-items:center;' +
        'width:20px;height:20px;border:2px solid white;border-radius:50%;cursor:pointer;' +
        'background:#235e50;color:white;font:600 12px system-ui;box-shadow:0 1px 5px #0003';
      button.onfocus = () => button.style.outline = '2px solid #235e50';
      button.onblur = () => button.style.outline = '';
      return {selector, button};
    });
    scheduleLayout();
  }
  function positionPins() {
    const placed = [];
    for (const pin of pins) {
      const {selector, button} = pin;
      if (!pin.target?.isConnected) {
        try { pin.target = document.querySelector(selector); } catch { button.remove(); continue; }
      }
      const r = pin.target?.getBoundingClientRect();
      if (!r?.width || !r.height || r.bottom <= 0 || r.top >= innerHeight ||
          r.right <= 0 || r.left >= innerWidth || pin.target === selected) {
        button.remove();
        continue;
      }
      const x = clamp(r.right - 12, 2, innerWidth - 26);
      let y = clamp(r.top - 12, 2, innerHeight - 26);
      const step = y < innerHeight / 2 ? 25 : -25;
      while (placed.some(p => Math.abs(x - p.x) < 25 && Math.abs(y - p.y) < 25) &&
             y + step >= 2 && y + step <= innerHeight - 26) y += step;
      placed.push({x, y});
      button.style.left = x + 'px';
      button.style.top = y + 'px';
      if (!button.isConnected) document.documentElement.append(button);
    }
  }
  const controls = 'a,button,input,select,textarea,label,summary,[role="button"],[role="link"]';
  const selectable = element => {
    if (!(element instanceof Element) || element === document.body || element === document.documentElement) return;
    return pins.find(pin => pin.button === element)?.target || element.closest(controls) || element;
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
    editorHeight = 138;
    positionPins();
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
      // WebKit can suppress click after a cancelled pointerdown on a focused pin.
      const press = name === 'pointerdown' && event.button === 0 &&
        (element?.matches(':disabled') || pins.some(pin => pin.button === event.target));
      if (event.isTrusted && (name === 'click' || press)) {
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
  return (next, nextPortraits, reduce, command, selectors = []) => {
    portraits = nextPortraits;
    if (reduce && !reduced) flight?.cancel();
    reduced = reduce;
    if (session === next) {
      if (!command && session) setPins(selectors);
      if (selected && command?.selection === selection && command.type === 'resize') {
        editorHeight = clamp(command.height, 130, 260);
        scheduleLayout();
      } else if (selected && command?.selection === selection && command.type === 'clear') {
        resizeObserver.unobserve(selected);
        hovered = selected = undefined;
        paint();
        positionPins();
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
    flight = nori = destination = hovered = selected = undefined;
    paint();
    setPins(session ? selectors : []);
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
