// Installed at document start so selection can intercept ordinary page clicks.
function installWakefoldPicker(send) {
  let session, hovered, selected, outline, pin, nori, flight, destination;
  let applying = false;
  const picking = () => session && !applying;
  let portraits, sheet, paper, eyes, blinkTimer, readTimer, aim;
  const media = matchMedia('(prefers-reduced-motion: reduce)');
  const still = () => reduced || media.matches;
  let selection = 0, reduced = false, pickedAt, lastBounds, layoutFrame = 0;
  let resizeObserver, pageObserver, editorHeight;
  const clamp = (n, lo, hi) => Math.max(lo, Math.min(n, hi));
  const transform = (x, y, angle = 0) => `translate3d(${x}px,${y}px,0) rotate(${angle}deg)`;
  const easeOutBack = t => {
    const back = 1.70158;
    const remaining = t - 1;
    return 1 + remaining ** 2 * ((back + 1) * remaining + back);
  };
  function gaze(x, y) {
    if (!eyes) return;
    const distance = Math.max(1, Math.hypot(x, y));
    eyes.style.transform = 'translate(' + 1.65 * x / distance + 'px,' + 1.2 * y / distance + 'px)';
  }
  function lookAtTarget() {
    if (applying) gaze(.6, -1);
    else if (aim) gaze(aim.x, aim.y);
    else gaze(0, 0);
  }
  function readNote() {
    if (!aim || still()) return;
    clearTimeout(readTimer);
    gaze(aim.editor, .72);
    readTimer = setTimeout(() => {
      readTimer = undefined;
      lookAtTarget();
    }, 780);
  }
  function blink() {
    if (!eyes || still()) return;
    eyes.animate([{scale:'1 1'}, {scale:'1 .12', offset:.42}, {scale:'1 1'}], {duration:145});
  }
  function motionPreference() {
    if (!nori) return;
    clearTimeout(blinkTimer);
    eyes.style.transition = still() ? 'none' : 'transform 125ms ease-out';
    sheet.style.transition = still() ? 'none' : 'transform 260ms ease-out';
    if (still()) {
      clearTimeout(readTimer);
      readTimer = undefined;
      for (const a of nori.getAnimations({subtree:true})) a.cancel();
      lookAtTarget();
    } else {
      const nextBlink = () => {
        if (!document.hidden) blink();
        blinkTimer = setTimeout(nextBlink, 3500 + Math.random() * 3500);
      };
      blinkTimer = setTimeout(nextBlink, 3200);
    }
  }
  media.addEventListener('change', motionPreference);
  function loadPortrait() {
    if (portraits?.paper) paper.src = portraits.paper;
    if (portraits?.eyes) eyes.src = portraits.eyes;
  }
  function enter() {
    nori = document.createElement('div');
    nori.setAttribute('aria-hidden', 'true');
    nori.style.cssText = 'all:initial;position:fixed;left:0;top:0;z-index:2147483646;pointer-events:none';
    const layer = tag => {
      const el = document.createElement(tag);
      el.style.cssText = 'all:initial;position:absolute;inset:0;width:100%;height:100%;pointer-events:none;object-fit:contain';
      return el;
    };
    sheet = layer('span');
    paper = layer('img');
    eyes = layer('img');
    paper.style.filter = 'drop-shadow(0 2px 2px #0003)';
    loadPortrait();
    sheet.append(paper, eyes);
    nori.append(sheet);
    document.documentElement.append(nori);
    motionPreference();
    rest();
    if (!still()) sheet.animate([
      {opacity:0, transform:'perspective(120px) rotateY(-83deg) translateY(6px)'},
      {opacity:1, transform:'perspective(120px) rotateY(9deg) translateY(-1px)', offset:.72},
      {transform:'perspective(120px) rotateY(0) translateY(0)'}
    ], {duration:340, easing:'ease-out'});
  }
  function leave() {
    clearTimeout(blinkTimer);
    clearTimeout(readTimer);
    if (!nori) return;
    const exiting = nori;
    if (still()) exiting.remove();
    else {
      const fold = sheet.animate([{}, {transform:'perspective(120px) rotateY(84deg)', opacity:0}],
        {duration:145, easing:'ease-in', fill:'forwards'});
      fold.onfinish = fold.oncancel = () => exiting.remove();
    }
    nori = sheet = paper = eyes = destination = flight = aim = undefined;
  }
  function placeNori(x, y, travel, size, angle = 0) {
    if (!nori) return;
    nori.style.visibility = 'visible';
    nori.style.width = nori.style.height = size + 'px';
    if (destination?.x === x && destination?.y === y && destination.angle === angle && destination.size === size) return;
    const animate = travel && !still();
    // Retarget from the rendered transform, including any bank from the previous flight.
    const current = animate && destination ? new DOMMatrixReadOnly(getComputedStyle(nori).transform) : null;
    destination = {x, y, size, angle};
    flight?.cancel();
    flight = undefined;
    nori.style.transform = transform(x, y, angle);
    if (!current) return;
    const {m41: fromX, m42: fromY} = current;
    const fromAngle = Math.atan2(current.m12, current.m11) * 180 / Math.PI;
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
      frames.push({transform: transform(left, top, fromAngle * (1 - approach) + angle * approach + bank * arc)});
    }
    frames.push({transform: transform(x, y, angle)});
    flight = nori.animate(frames, {duration: clamp(220 + distance * .32, 250, 510)});
  }
  function rest() {
    const size = destination?.size ?? 44;
    const x = destination?.x ?? 9, y = destination?.y ?? innerHeight - size - 9;
    placeNori(clamp(x, 0, innerWidth - size), clamp(y, 0, innerHeight - size), false, size);
  }
  function setApplying(pending) {
    applying = pending;
    if (pending) {
      if (selected) release(false);
      hovered = undefined;
      paint();
    }
    sheet.style.transform = pending ? 'rotate(-7deg) translateY(-1px)' : 'none';
    lookAtTarget();
  }
  function release(saved) {
    clearTimeout(readTimer);
    resizeObserver.unobserve(selected);
    hovered = selected = aim = undefined;
    paint();
    positionPins();
    gaze(0, 0);
    rest();
    if (!still() && saved) {
      blink();
      sheet.animate([{transform:'none'}, {transform:'translateY(3px) rotate(5deg) scaleY(.92)', offset:.4},
        {transform:'none'}], {duration:290, easing:'ease-in-out'});
    }
  }
  function position(travel) {
    if (!selected?.isConnected || innerWidth < 1 || innerHeight < 1) return null;
    const r = selected.getBoundingClientRect();
    if (r.bottom <= 0 || r.top >= innerHeight || r.right <= 0 || r.left >= innerWidth) return null;
    const pad = 7, gap = 9;
    const size = Math.min(44, innerWidth * .15);
    const right = innerWidth - r.right, below = innerHeight - r.bottom;
    const available = Math.max(right, r.left) - pad - gap - size - 3;
    const preferred = available >= 252 ? Math.min(292, available) : 292;
    const width = Math.min(preferred, Math.max(1, innerWidth - 2 * pad - size - 3));
    const height = Math.min(editorHeight, Math.max(1, innerHeight - 2 * pad));
    const blockWidth = width + size + 3;
    const x = clamp(r.left + r.width * pickedAt.x, 0, innerWidth);
    const y = clamp(r.top + r.height * pickedAt.y, 0, innerHeight);
    const fitX = left => clamp(left, pad, innerWidth - pad - blockWidth);
    const fitY = top => clamp(top, pad, innerHeight - pad - height);
    // Keep the whole group (including Nori) outside the target. When
    // the target fills the viewport, protect the point the person picked.
    const horizontal = Math.max(right, r.left) >= blockWidth + gap + pad;
    const vertical = Math.max(below, r.top) >= height + gap + pad;
    const dialogOnLeft = horizontal ? r.left > right : x > innerWidth / 2;
    const left = horizontal
      ? fitX(dialogOnLeft ? r.left - gap - blockWidth : r.right + gap)
      : fitX(x - (dialogOnLeft ? blockWidth - size / 2 : size / 2));
    const top = horizontal ? fitY(y - 24)
      : vertical ? fitY(below >= height + gap + pad ? r.bottom + gap : r.top - gap - height)
      : fitY(y < innerHeight / 2 ? y + gap : y - gap - height);
    const nx = dialogOnLeft ? left + width + 3 : left;
    const dx = x - nx - size / 2, dy = y - top - size / 2;
    aim = {x:dx, y:dy, editor:dialogOnLeft ? -1 : 1};
    placeNori(nx, top + 3, travel, size, Math.sign(dx) * 5);
    if (!readTimer) lookAtTarget();
    return {left: (dialogOnLeft ? left : left + size + 3) / innerWidth, top: top / innerHeight,
      width: width / innerWidth, height: height / innerHeight};
  }
  function layout() {
    layoutFrame = 0;
    if (!session) return;
    paint();
    const bounds = selected && position(flight?.playState === 'running');
    positionPins(bounds);
    if (!selected) { rest(); return; }
    if (!bounds) {
      nori.style.visibility = 'hidden';
      flight?.cancel();
      flight = undefined;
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
        'font:600 12px system-ui;box-shadow:0 1px 5px #0003';
      button.style.background = portraits?.accent || '#285d48';
      button.style.color = portraits?.ink || 'white';
      button.onfocus = () => button.style.outline = '2px solid #235e50';
      button.onblur = () => button.style.outline = '';
      return {selector, button};
    });
    scheduleLayout();
  }
  function positionPins(bounds) {
    const occupied = [];
    if (bounds) occupied.push({
      x: bounds.left * innerWidth, y: bounds.top * innerHeight,
      w: bounds.width * innerWidth, h: bounds.height * innerHeight
    });
    const free = ({x, y}) => !occupied.some(p =>
      x < p.x + p.w + 2 && x + 26 > p.x && y < p.y + p.h + 2 && y + 26 > p.y);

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
      // Prefer the upper-right corner. Try the other corners when the card
      // or another pin would obscure the number.
      const corners = [[r.right, r.top], [r.left, r.top], [r.right, r.bottom], [r.left, r.bottom]];
      const point = corners.map(([x,y]) => ({
        x: clamp(x - 12, 2, innerWidth - 26), y: clamp(y - 12, 2, innerHeight - 26)
      })).find(free);
      if (!point) {
        button.remove();
        continue;
      }
      const {x, y} = point;
      occupied.push({x, y, w:24, h:24});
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
        'box-sizing:border-box;border:2px ' + style + ';border-radius:5px;';
    }
    overlay.style.borderColor = portraits?.accent || '#285d48';
    if (style === 'dashed') {
      overlay.style.opacity = '.68';
    }
    if (!overlay.isConnected) document.documentElement.append(overlay);
    const radius = getComputedStyle(element).borderTopLeftRadius;
    Object.assign(overlay.style, {left: rect.left - 4 + 'px', top: rect.top - 4 + 'px',
      width: rect.width + 8 + 'px', height: rect.height + 8 + 'px',
      borderRadius: 'max(6px, calc(' + radius + ' + 4px))',
      boxShadow: '0 0 0 1px #0002, inset 0 0 0 1px #fff6'});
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
    clearTimeout(readTimer);
    readTimer = undefined;
    selected = element;
    resizeObserver.observe(element);
    const rect = element.getBoundingClientRect();
    pickedAt = event.detail || event.type === 'pointerdown'
      ? {x: clamp((event.clientX - rect.left) / (rect.width || 1), 0, 1),
         y: clamp((event.clientY - rect.top) / (rect.height || 1), 0, 1)}
      : {x: .5, y: .5};
    selection++;
    editorHeight = 138;
    paint();
    const bounds = position(true);
    positionPins(bounds);
    lastBounds = JSON.stringify(bounds);
    send({type: 'review-target', session, selection, target, bounds});
  }
  function consume(event) {
    event.preventDefault();
    event.stopImmediatePropagation();
  }
  addEventListener('pointermove', event => {
    if (!picking()) return;
    hovered = selectable(event.target);
    if (destination && !still()) {
      const {x, y, size} = destination;
      gaze((event.clientX - x - size / 2) / 80, (event.clientY - y - size / 2) / 80);
    }
    paint();
  }, true);
  addEventListener('pointerout', event => {
    if (!picking() || event.relatedTarget) return;
    hovered = undefined;
    if (!readTimer) lookAtTarget();
    paint();
  }, true);
  for (const name of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu']) {
    addEventListener(name, event => {
      if (!picking()) return;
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
    if (!picking() || !event.isTrusted) return;
    const element = selectable(event.target);
    if (element && (event.key === 'Enter' || event.key === ' ')) {
      consume(event);
      if (!event.repeat) select(element, event);
    }
  }, true);
  addEventListener('focusin', event => {
    if (!picking()) return;
    hovered = selectable(event.target);
    paint();
  }, true);
  for (const name of ['resize', 'scroll']) addEventListener(name, scheduleLayout, true);
  return (next, nextPortraits, reduce, command, selectors = [], pending = false) => {
    if (command && (next !== session || !picking())) return;
    if (!command) portraits = nextPortraits;
    if (reduced !== reduce) {
      reduced = reduce;
      motionPreference();
    }
    if (session === next) {
      if (!command && session) {
        setPins(pending ? [] : selectors);
        loadPortrait();
        if (pending !== applying) setApplying(pending);
      }
      if (command?.type === 'locate') {
        const element = pins[command.index]?.target;
        if (element?.isConnected) {
          element.scrollIntoView({block:'center', inline:'nearest', behavior:'instant'});
          select(element, {});
        }
        return;
      }
      if (!selected || command?.selection !== selection) return;
      if (command.type === 'resize') {
        editorHeight = clamp(command.height, 130, 260);
        scheduleLayout();
      } else if (command.type === 'read') readNote();
      else if (command.type === 'clear') release(command.saved);
      return;
    }
    session = next;
    resizeObserver?.disconnect();
    pageObserver?.disconnect();
    cancelAnimationFrame(layoutFrame);
    layoutFrame = 0;
    leave();
    hovered = selected = undefined;
    paint();
    setPins(session && !pending ? selectors : []);
    if (!session) return;
    enter();
    setApplying(pending);
    resizeObserver = new ResizeObserver(scheduleLayout);
    resizeObserver.observe(document.documentElement);
    pageObserver = new MutationObserver(scheduleLayout);
    pageObserver.observe(document.documentElement, {subtree:true, childList:true});
  };
}
