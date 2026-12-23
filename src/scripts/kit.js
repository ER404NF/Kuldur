// Kuldur's helper inside a page. It runs in an isolated world: it sees the same
// page as the page's own scripts, but they cannot see or change it. One copy
// lives in every frame. Everything it returns is untrusted page content.
(() => {
  if (globalThis.kuldur) return;
  const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const cut = (s, n) => (s.length > n ? s.slice(0, n - 1) + '…' : s);
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  // ------------------------------------------------------------ page elements

  const PICK =
    'a[href],button,input,textarea,select,summary,[contenteditable=""],[contenteditable=true],[onclick],' +
    '[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=option],' +
    '[role=menuitemcheckbox],[role=menuitemradio],[role=combobox],[role=textbox],[role=searchbox],[role=slider],[role=treeitem]';
  const OVERLAY = 'dialog[open],[role=dialog],[role=alertdialog],[aria-modal=true]';
  const SECRET = /passw|passcode|kennwort|contrase|mot de passe|cvv|cvc|card.?(number|no\b)|kreditkarte|security.?code|\biban\b|\bssn\b/i;

  let epoch = -1;
  let next = 1;
  let numbers = new WeakMap();
  let byNumber = new Map();

  /** Every element below root, through open shadow roots. */
  function* deep(root) {
    for (const el of root.querySelectorAll('*')) {
      yield el;
      if (el.shadowRoot) yield* deep(el.shadowRoot);
    }
  }
  const parentOf = (el) => el.assignedSlot || el.parentElement || (el.getRootNode() instanceof ShadowRoot ? el.getRootNode().host : null);
  function closest(el, selector) {
    if (el.getRootNode() === document) return el.closest(selector);
    for (let e = el; e; e = parentOf(e)) if (e.matches(selector)) return e;
    return null;
  }
  const within = (outer, el) => {
    for (let e = el; e; e = parentOf(e)) if (e === outer) return true;
    return false;
  };
  const visible = (el) => {
    if (el.checkVisibility && !el.checkVisibility({ visibilityProperty: true })) return false;
    const box = el.getBoundingClientRect();
    return box.width > 1 && box.height > 1;
  };
  const labelBox = (el) => (el.labels && [...el.labels].find(visible)) || null;

  const kindOf = (el) => {
    const tag = el.tagName;
    const type = (el.getAttribute('type') || '').toLowerCase();
    const role = (el.getAttribute('role') || '').toLowerCase();
    if (tag === 'SELECT') return 'drop-down';
    if (tag === 'TEXTAREA') return 'field';
    if (tag === 'INPUT') {
      if (type === 'checkbox' || type === 'radio') return type;
      if (type === 'submit' || type === 'image') return 'submit button';
      if (type === 'button' || type === 'reset') return 'button';
      if (type === 'file') return 'file upload';
      if (type === 'hidden') return '';
      return 'field';
    }
    if (tag === 'BUTTON') return type !== 'button' && type !== 'reset' && el.form ? 'submit button' : 'button';
    if (el.isContentEditable || role === 'textbox' || role === 'searchbox') return 'field';
    if (tag === 'A' && el.hasAttribute('href')) {
      const plain = /^https?:$/.test(el.protocol) && el.getAttribute('href').trim() !== '#';
      // A "link" that holds or acts as a button can do more than open an address.
      if (plain && (!role || role === 'link') && !el.querySelector('button,input,select,textarea,[role=button]')) return 'link';
      return 'button';
    }
    if (tag === 'SUMMARY') return 'button';
    return role && role !== 'link' ? role : 'button';
  };

  const labelOf = (el) => {
    const own = () => {
      const by = el.getAttribute('aria-labelledby');
      if (by) {
        const text = clean(by.split(/\s+/).map((id) => (el.getRootNode().getElementById(id) || {}).innerText || '').join(' '));
        if (text) return text;
      }
      return clean(el.getAttribute('aria-label'));
    };
    const field = /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName);
    const button = field && /^(submit|button|reset)$/i.test(el.type);
    let text = own();
    if (!text && button) text = clean(el.value) || el.type;
    if (!text && field && el.labels && el.labels.length) {
      text = clean([...el.labels].map((l) => l.innerText).join(' '));
    }
    if (!text && !field && !el.isContentEditable) text = clean(el.innerText);
    if (!text) text = clean(el.getAttribute('placeholder') || el.title || el.getAttribute('alt'));
    if (!text && !field) {
      const inner = el.querySelector('img[alt],svg title,[aria-label],[title]');
      if (inner) text = clean(inner.getAttribute('alt') || inner.getAttribute('aria-label') || inner.getAttribute('title') || inner.textContent);
    }
    if (!text) text = clean(el.name || el.id);
    return cut(text, 80);
  };

  const secret = (el) => {
    if (!/^(INPUT|TEXTAREA)$/.test(el.tagName) && !el.isContentEditable) return false;
    const auto = (el.getAttribute('autocomplete') || '').toLowerCase();
    if (el.type === 'password' || auto.includes('cc-') || auto.includes('password') || auto.includes('one-time-code')) return true;
    if (kindOf(el) !== 'field') return false;
    if (/disc|circle|square/.test(getComputedStyle(el).webkitTextSecurity || '')) return true;
    return SECRET.test([el.name, el.id, el.getAttribute('placeholder'), labelOf(el)].join(' '));
  };

  const stateOf = (el, kind) => {
    const out = [];
    const aria = (name) => el.getAttribute('aria-' + name);
    if (kind === 'checkbox' || kind === 'radio' || kind === 'switch' || kind.startsWith('menuitem')) {
      const on = 'checked' in el ? el.checked : aria('checked') === null ? null : aria('checked') === 'true';
      if (on !== null) out.push(on ? 'on' : 'off');
    }
    if (kind === 'field') {
      const value = 'value' in el ? el.value : el.innerText;
      if (value && clean(value)) out.push(secret(el) ? 'filled' : `= "${cut(clean(value), 60)}"`);
      if (el.required) out.push('required');
      if (el.readOnly) out.push('read-only');
    }
    if (kind === 'drop-down') {
      const names = [...el.options].map((o) => cut(clean(o.label || o.text), 30));
      out.push(`= "${names[el.selectedIndex] || ''}"`);
      out.push('options: ' + names.slice(0, 8).join(' | ') + (names.length > 8 ? ` | … ${names.length} in all` : ''));
    }
    if (aria('expanded')) out.push(aria('expanded') === 'true' ? 'open' : 'closed');
    else if (el.tagName === 'SUMMARY' && el.parentElement) out.push(el.parentElement.open ? 'open' : 'closed');
    if (aria('selected') === 'true' || aria('pressed') === 'true') out.push('selected');
    if (aria('current') && aria('current') !== 'false') out.push('current');
    if (el.disabled || aria('disabled') === 'true') out.push('disabled');
    return out.join(', ');
  };

  const describe = (el) => {
    const kind = kindOf(el);
    return {
      kind,
      label: labelOf(el),
      state: stateOf(el, kind),
      sensitive: secret(el),
      href: kind === 'link' ? el.href : '',
      action: kind === 'submit button' && el.form ? el.formAction || el.form.action || '' : '',
      download: el.hasAttribute('download'),
    };
  };

  /** Buttons made of plain boxes: a pointer cursor that starts at this element. */
  const looksClickable = (el) => {
    if (!/^(DIV|SPAN|LI|TD|IMG|SVG|LABEL|P)$/i.test(el.tagName) || getComputedStyle(el).cursor !== 'pointer') return false;
    const up = parentOf(el);
    if (up && getComputedStyle(up).cursor === 'pointer') return false;
    if (closest(el, 'a[href],button,label,summary,[role=button]') || el.querySelector(PICK)) return false;
    const text = clean(el.innerText || el.getAttribute('aria-label') || el.title);
    return text.length > 0 && text.length < 80;
  };

  function numberOf(el) {
    let n = numbers.get(el);
    if (!n) {
      n = next++;
      numbers.set(el, n);
      byNumber.set(n, el);
    }
    return n;
  }

  const isShown = (el, kind) => visible(el) || (/^(checkbox|radio)$/.test(kind) && !!labelBox(el));

  /** Every element that can be used, without its label: pages can have thousands. */
  function* usable() {
    let boxes = 0;
    for (const el of deep(document)) {
      let hit = el.matches(PICK);
      if (!hit && boxes < 4000 && /^(DIV|SPAN|LI|TD|IMG|LABEL)$/.test(el.tagName)) {
        boxes++;
        hit = looksClickable(el);
      }
      const kind = hit && kindOf(el);
      if (kind) yield { el, kind };
    }
  }

  /** What an element looks like, to see later whether it changed. */
  const signature = (el, kind) =>
    kind === 'link' ? `${el.href} ${el.textContent.length}` : `${kind}|${labelOf(el)}|${stateOf(el, kind)}`;

  /** The elements worth showing, best first: pop-ups, then main content, then menus. */
  function list({ find = '', screen = false, only = null, budget = 1500 }) {
    const words = clean(find).toLowerCase();
    const overlays = [...deep(document)].some((el) => el.matches(OVERLAY));
    const here = location.href.split('#')[0];
    const found = [];
    for (const { el, kind } of usable()) {
      if (only && !only(el, kind)) continue;
      let rank = kind === 'link' ? 2 : kind === 'field' || kind === 'drop-down' ? 0 : 1;
      if (overlays && closest(el, OVERLAY)) rank -= 100;
      else if (closest(el, 'nav,footer,aside,[role=navigation],[role=contentinfo],[role=complementary]')) rank += 20;
      else if (kind !== 'field' && closest(el, 'header,[role=banner]')) rank += 10;
      if (kind === 'link' && el.href.split('#')[0] === here) rank += 5;
      if (screen) {
        const box = el.getBoundingClientRect();
        if (box.bottom <= 0 || box.top >= innerHeight) rank += 50;
      }
      found.push({ el, kind, rank });
    }
    found.sort((a, b) => a.rank - b.rank);
    const items = [];
    const seen = new Set();
    for (const { el, kind } of found) {
      if (words && !clean(el.textContent + ' ' + labelOf(el)).toLowerCase().includes(words)) continue;
      if (!isShown(el, kind)) continue;
      const label = labelOf(el);
      if (!label && kind !== 'field' && kind !== 'drop-down') continue;
      if (kind === 'link') {
        const key = label + ' ' + el.href;
        if (seen.has(key)) continue;
        seen.add(key);
      }
      const state = stateOf(el, kind);
      const cost = 12 + kind.length + label.length + state.length;
      if (cost > budget) return { items, more: 1 };
      budget -= cost;
      const away = kind === 'link' && el.host !== location.host ? el.host : '';
      items.push({ n: numberOf(el), kind, label, state, away });
    }
    return { items, more: 0 };
  }

  // --------------------------------------------------------------- page text

  const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'SVG', 'svg', 'IFRAME', 'CANVAS', 'VIDEO', 'AUDIO', 'OBJECT', 'SELECT', 'TEXTAREA', 'HEAD', 'MATH', 'math']);
  const CHROME = 'nav,footer,aside,button,[role=navigation],[role=contentinfo],[role=complementary],[role=search],[role=menu],[role=menubar],[role=toolbar]';
  const CLUTTER = /(^|[-_\s])(nav|navbar|navbox|menu|sidebar|breadcrumbs?|cookies?|consent|share|sharing|social|related|recommend(ed|ations)?|newsletter|subscribe|promo|advert\w*|ads?|sponsor\w*|footer|toc|mw-editsection|reflist|noprint|skip-link)($|[-_\s])/i;
  const INLINE = new Set(['A', 'ABBR', 'B', 'BDI', 'CITE', 'CODE', 'EM', 'FONT', 'I', 'KBD', 'LABEL', 'MARK', 'Q', 'S', 'SMALL', 'STRONG', 'SUB', 'SUP', 'TIME', 'U', 'VAR', 'INPUT', 'WBR']);

  /** Text of a part of the page, with headings, lists, tables and code kept readable. */
  function textOf(root, { tidy = true, at = false } = {}) {
    let out = '';
    let offset = -1;
    const whole = Math.max(1, (root.textContent || '').length);
    const line = () => {
      out = out.replace(/[ \t]+$/, '');
      if (out && !out.endsWith('\n')) out += '\n';
    };
    const walk = (node, pre) => {
      if (node.nodeType === 3) {
        let text = node.nodeValue;
        if (!pre) {
          text = text.replace(/\s+/g, ' ');
          if (/(^|\s)$/.test(out)) text = text.replace(/^ /, '');
        }
        out += text;
        return;
      }
      if (node.nodeType !== 1 || SKIP.has(node.tagName)) return;
      const el = node;
      const tag = el.tagName;
      if (tag === 'BR') return void (out += '\n');
      if (el.checkVisibility && !el.checkVisibility({ visibilityProperty: true }) && getComputedStyle(el).display !== 'contents') return;
      if (tidy && el !== root) {
        if (el.matches(CHROME)) return;
        if (tag === 'SUP' && /^\[.{1,4}\]$/.test(clean(el.textContent))) return;
        if (tag === 'HEADER' && !closest(el, 'article,main,[role=main]')) return;
        const name = (typeof el.className === 'string' ? el.className : '') + ' ' + el.id;
        if (name.length > 1 && CLUTTER.test(name) && el.textContent.length < whole * 0.4) return;
      }
      const block = !INLINE.has(tag) && (tag !== 'SPAN' || !/^inline|^contents/.test(getComputedStyle(el).display));
      if (at && offset < 0 && block && el.children.length < 4) {
        const box = el.getBoundingClientRect();
        if (box.height > 0 && box.bottom > 70 && box.top > -40) offset = out.length;
      }
      if (tag === 'TD' || tag === 'TH') {
        if (out && !out.endsWith('\n')) out += ' | ';
      } else if (block) {
        line();
        if (/^H[1-6]$/.test(tag)) out += (out ? '\n' : '') + '#'.repeat(+tag[1]) + ' ';
        else if (tag === 'LI') out += '- ';
        else if (tag === 'P' && out && tidy) out += '\n';
      }
      const inner = pre || tag === 'PRE';
      if (el.shadowRoot) for (const child of el.shadowRoot.childNodes) walk(child, inner);
      else if (tag === 'SLOT' && el.assignedNodes().length) for (const child of el.assignedNodes()) walk(child, inner);
      else for (const child of el.childNodes) walk(child, inner);
      if (block && tag !== 'TD' && tag !== 'TH') line();
    };
    walk(root, false);
    const before = offset > 0 ? squeeze(out.slice(0, offset)).length : 0;
    return { text: squeeze(out), at: before };
  }
  const squeeze = (s) =>
    s.replace(/[​­]/g, '').replace(/[ \t]+\n/g, '\n').replace(/^(#+|-) *\n+/gm, '').replace(/\n{3,}/g, '\n\n').trim();

  /** The part of the page that holds the article, or the whole body. */
  function mainRoot() {
    const size = (el) => (el.textContent || '').length;
    const mains = [...document.querySelectorAll('main,[role=main]')].filter(visible);
    const articles = [...document.querySelectorAll('article')].filter(visible).sort((a, b) => size(b) - size(a));
    const total = articles.reduce((sum, el) => sum + size(el), 0);
    if (articles.length && size(articles[0]) > 600 && size(articles[0]) > total * 0.6) return articles[0];
    const main = mains.sort((a, b) => size(b) - size(a))[0];
    if (main && size(main) > 200) return main;
    // No marks: the box that directly holds most of the paragraphs.
    const scores = new Map();
    for (const p of document.querySelectorAll('p,pre')) {
      const long = clean(p.textContent).length;
      if (long < 60) continue;
      for (let up = p.parentElement, share = 1; up && up !== document.body && share > 0.2; up = up.parentElement, share /= 2) {
        scores.set(up, (scores.get(up) || 0) + long * share);
      }
    }
    const best = [...scores].sort((a, b) => b[1] - a[1])[0];
    return best && best[1] > 600 ? best[0] : null;
  }

  function pageText(at) {
    const body = document.body;
    if (!body) return { text: '', at: 0 };
    const root = mainRoot();
    if (root) {
      const main = textOf(root, { at });
      if (main.text.length > 500) return main;
    }
    const tidy = textOf(body, { at });
    if (tidy.text.length > 200) return tidy;
    const all = textOf(body, { tidy: false, at });
    return all.text.length > tidy.text.length * 1.3 ? all : tidy;
  }

  // ---------------------------------------------------------- search results

  function realAddress(href) {
    try {
      const u = new URL(href, location.href);
      if (/(^|\.)duckduckgo\.com$/.test(u.hostname) && u.pathname.startsWith('/l/')) return u.searchParams.get('uddg') || '';
      if (/(^|\.)bing\.com$/.test(u.hostname) && u.pathname.startsWith('/ck/')) {
        const code = (u.searchParams.get('u') || '').replace(/^a1/, '').replace(/-/g, '+').replace(/_/g, '/');
        return new TextDecoder().decode(Uint8Array.from(atob(code), (c) => c.charCodeAt(0)));
      }
      return u.href;
    } catch (e) {
      return '';
    }
  }

  function results() {
    const out = [];
    const seen = new Set();
    const rows = document.querySelectorAll('.result, [data-testid="result"], li.b_algo, ul.results-standard > li');
    for (const row of rows) {
      if (row.matches('.result--ad') || row.querySelector('.badge--ad')) continue;
      const a = row.querySelector('a.result__a, a[data-testid="result-title-a"], h2 a[href], a.title');
      if (!a) continue;
      const url = realAddress(a.href);
      if (!/^https?:/.test(url) || seen.has(url) || new URL(url).pathname === '/y.js') continue;
      if (!clean(a.innerText)) continue; // a picture link; the same page often follows with its title
      seen.add(url);
      const note = row.querySelector('.result__snippet, [data-result="snippet"], .b_caption p, .b_lineclamp2, p.s');
      out.push({ title: cut(clean(a.innerText), 90), url, snippet: cut(clean(note ? note.innerText : ''), 160) });
      if (out.length >= 8) break;
    }
    return out;
  }

  // -------------------------------------------------------------- bot checks

  /** Does this page ask to prove that a person is there? Kuldur never answers that. */
  function challenge() {
    const wall =
      '#challenge-form,#challenge-running,#challenge-stage,.anomaly-modal__modal,form#captcha-form,#b_captcha,#px-captcha,.g-recaptcha,.h-captcha,.cf-turnstile,altcha-widget,' +
      'iframe[src*="challenges.cloudflare.com"],iframe[src*="hcaptcha.com"],iframe[src*="recaptcha"],iframe[src*="captcha-delivery.com"]';
    const title = /^\s*(just a moment|attention required|are you a (robot|human)|robot check|verify(ing)? (that )?you are|security check|human verification|captcha\s*$|verification required|one last step|pardon our interruption)/i;
    const text = document.body ? document.body.innerText : '';
    if (title.test(document.title) && text.length < 3000) return true;
    if (text.length > 1500) return !!document.querySelector('.anomaly-modal__modal,#challenge-form');
    if (/confirm (that )?you('| a)re (a |not a )?(human|robot)|unusual traffic from your|bots use duckduckgo|press (&|and) hold to confirm|complete the (challenge|captcha) to continue/i.test(text)) return true;
    // A small captcha on an ordinary form is part of the form; alone on a page it is a wall.
    return [...document.querySelectorAll(wall)].some(visible) && text.length < 400;
  }

  // --------------------------------------------------------- cookie questions

  const REFUSE = /^(reject all|reject|reject (all |optional |additional |non-essential )?cookies|decline all|decline|decline (all |optional )?cookies|deny|deny all|refuse all|only necessary|necessary only|essential only|use necessary cookies only|only essential cookies|accept only (essential|necessary)( cookies)?|continue without accepting|alle ablehnen|ablehnen|nur notwendige|nur notwendige cookies|tout refuser|refuser|continuer sans accepter|rifiuta tutto|rifiuta|rechazar todo|rechazar|rejeitar tudo|weigeren|alles weigeren|odrzuć wszystko|tümünü reddet|reddet)$/i;
  const COOKIES = /cookie|consent|gdpr|tracking|datenschutz|partners/i;
  let watching = 0;

  /** "Reject" means cookies only inside a box that talks about cookies. */
  function aboutCookies(button) {
    for (let e = parentOf(button), i = 0; e && i < 25; e = parentOf(e), i++) {
      if (e === document.body || e === document.documentElement) break;
      const text = e.innerText || '';
      if (text.length > 6000) return false;
      if (COOKIES.test(text)) {
        const style = getComputedStyle(e);
        const name = `${e.id} ${typeof e.className === 'string' ? e.className : ''}`;
        if (/fixed|sticky/.test(style.position) || closest(e, OVERLAY) || COOKIES.test(name)) return true;
      }
    }
    return window !== top && COOKIES.test(document.body ? document.body.innerText.slice(0, 6000) : '');
  }

  function refuseCookies() {
    for (const el of deep(document)) {
      if (!el.matches('button,[role=button],input[type=button],input[type=submit],a')) continue;
      if (!REFUSE.test(clean(el.innerText || el.value || el.getAttribute('aria-label')))) continue;
      if (!visible(el) || !aboutCookies(el)) continue;
      el.click();
      return true;
    }
    return false;
  }

  /** Decline cookies now, and for a while if the question comes late. Nobody waits for it. */
  async function cookies() {
    if (watching) return;
    watching = 1;
    // A click before the page is wired up does nothing, so press again if the question stays.
    for (let i = 0, pressed = 0; i < 16 && pressed < 3; i++) {
      if (refuseCookies()) pressed++;
      await sleep(i < 8 && !pressed ? 250 : 1000);
    }
  }

  // ----------------------------------------------------------------- waiting

  function watch() {
    const state = { last: performance.now(), count: 0 };
    const observer = new MutationObserver(() => {
      state.last = performance.now();
      state.count++;
    });
    observer.observe(document, { subtree: true, childList: true, characterData: true });
    state.stop = () => observer.disconnect();
    return state;
  }

  /** Still filling in: an empty main part, or a loading mark on the screen. */
  function unfinished(text, spent) {
    if (!document.scripts.length) return false;
    // A player that is there before the page around it.
    if (spent < 4000 && clean(text).length < 40 && document.querySelector('video')) return true;
    if (!text.trim()) return !document.querySelector('video,canvas,img');
    if (text.length < 400 && /^\s*(loading|please wait|just a moment|checking your browser)/i.test(text)) return true;
    const shell = document.querySelector('main,[role=main],#root,#app,#__next');
    if (shell && clean(shell.innerText).length < 40 && !shell.querySelector('input,textarea,video,canvas,img,iframe')) return true;
    return [...document.querySelectorAll('[aria-busy=true],[role=progressbar],[class*=skeleton i],[class*=spinner i]')]
      .slice(0, 20)
      .some((el) => visible(el) && el.getBoundingClientRect().top < innerHeight);
  }

  /** Wait until the page can be read, no longer. Images and ads do not count. */
  async function ready(max) {
    const start = performance.now();
    const page = watch();
    cookies();
    for (;;) {
      const now = performance.now();
      const spent = now - start;
      if (spent > max) break;
      if (document.readyState !== 'loading' && document.body) {
        const complete = document.readyState === 'complete';
        const calm = now - page.last;
        if (calm >= (complete ? 120 : 250) || spent > 2500) {
          const text = document.body.innerText || '';
          const scripts = document.scripts.length > 0;
          const enough = text.length > 200 || !scripts || spent > 1200;
          if ((enough && !unfinished(text, spent)) || spent > Math.min(max, 5000)) break;
          await sleep(60);
        }
      }
      await sleep(30);
    }
    page.stop();
    return Math.round(performance.now() - start);
  }

  /** After an action: wait for the page to stop changing. */
  async function settle(min, max) {
    const start = performance.now();
    const page = watch();
    await sleep(min);
    while (performance.now() - start < max && performance.now() - page.last < 180) await sleep(30);
    page.stop();
    return page.count;
  }

  // ------------------------------------------------------------ what changed

  let before = null;
  const linesNow = () => (document.body ? textOf(document.body, { tidy: false }).text.split('\n').map(clean).filter(Boolean) : []);
  const elementsNow = () => {
    const map = new Map();
    for (const { el, kind } of usable()) if (isShown(el, kind)) map.set(el, signature(el, kind));
    return map;
  };

  function mark() {
    before = { lines: linesNow(), elements: elementsNow(), url: location.href, title: document.title, y: scrollY };
    return true;
  }

  function changes(budget) {
    if (!before) return { lost: true };
    const count = (lines) => lines.reduce((m, l) => m.set(l, (m.get(l) || 0) + 1), new Map());
    const extra = (from, to) => {
      const left = count(to);
      return from.filter((l) => {
        const n = left.get(l) || 0;
        if (n) left.set(l, n - 1);
        return !n;
      });
    };
    const now = linesNow();
    const added = extra(now, before.lines);
    const gone = extra(before.lines, now);
    const old = before.elements;
    const { items, more } = list({ budget, only: (el, kind) => old.get(el) !== signature(el, kind) });
    return {
      url: location.href,
      moved: location.href !== before.url,
      title: document.title,
      added: added.join('\n'),
      gone: gone.join('\n'),
      items,
      more,
    };
  }

  // ----------------------------------------------------------------- actions

  function get(n) {
    const el = byNumber.get(n);
    return el && el.isConnected ? el : null;
  }

  function look(n) {
    const el = get(n);
    return el ? describe(el) : null;
  }

  function focused() {
    let el = document.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    return el;
  }

  const topAt = (x, y) => {
    let hit = document.elementFromPoint(x, y);
    while (hit && hit.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    return hit;
  };

  /** Bring an element to the middle of the screen and find a point to press. */
  async function locate(n) {
    let el = get(n);
    if (!el) return null;
    const info = describe(el);
    if (!visible(el)) el = labelBox(el) || el;
    if (el.tagName === 'A') el.removeAttribute('target');
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    await sleep(30);
    const boxes = [...el.getClientRects()].filter((b) => b.width > 1 && b.height > 1);
    const box = boxes[0] || el.getBoundingClientRect();
    info.x = box.left + box.width / 2;
    info.y = box.top + box.height / 2;
    info.covered = 'something';
    for (const [fx, fy] of [[0.5, 0.5], [0.15, 0.5], [0.85, 0.5], [0.5, 0.2], [0.5, 0.8]]) {
      const x = box.left + box.width * fx;
      const y = box.top + box.height * fy;
      const hit = topAt(x, y);
      if (!hit) continue;
      if (within(el, hit)) return { ...info, x, y, covered: '' };
      info.covered = cut(clean(hit.innerText || hit.getAttribute('aria-label')), 60) || info.covered;
    }
    return info;
  }

  /** The same without the mouse, for elements that something lies over. */
  function press(n) {
    const el = get(n);
    if (el) el.click();
    return !!el;
  }

  /** Put the typing cursor in a field with its old text selected. */
  function focus(n, select) {
    const el = get(n);
    if (!el) return 'gone';
    if (secret(el)) return 'secret';
    if (el.disabled || el.readOnly) return 'locked';
    if (focused() !== el) el.focus({ preventScroll: true });
    // A field may open an editor of its own (search boxes do): type there.
    const target = focused();
    if (!target || (target !== el && !within(el, target))) return 'lost';
    if (secret(target)) return 'secret';
    if (select) {
      if (target.select) target.select();
      else if (target.isContentEditable) getSelection().selectAllChildren(target);
    }
    return 'ok';
  }

  function value(n) {
    const el = get(n);
    if (!el || secret(el)) return '';
    return cut(clean('value' in el ? el.value : el.innerText), 200);
  }

  function choose(n, wanted) {
    const el = get(n);
    if (!el) return { error: 'gone' };
    if (el.tagName !== 'SELECT') return { error: 'not a drop-down' };
    const w = clean(wanted).toLowerCase();
    const names = [...el.options].map((o) => clean(o.label || o.text).toLowerCase());
    let i = names.indexOf(w);
    if (i < 0) i = [...el.options].findIndex((o) => o.value.toLowerCase() === w);
    if (i < 0 && w) i = names.findIndex((t) => t.startsWith(w));
    if (i < 0 && w) i = names.findIndex((t) => t.includes(w));
    if (i < 0 || el.options[i].disabled) return { error: 'no such option', options: cut([...el.options].map((o) => clean(o.label || o.text)).join(' | '), 600) };
    if (el.multiple) el.options[i].selected = !el.options[i].selected;
    else el.selectedIndex = i;
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { chosen: clean(el.options[i].label || el.options[i].text) };
  }

  // ------------------------------------------------------------------ a read

  function begin(options) {
    if (options.epoch !== epoch) {
      epoch = options.epoch;
      numbers = new WeakMap();
      byNumber = new Map();
    }
    next = Math.max(options.next || 1, 1);
  }

  function read(options) {
    begin(options);
    const out = { url: location.href, title: clean(document.title), type: document.contentType, challenge: challenge() };
    if (options.results) out.results = results();
    const { text, at } = options.frame ? { ...textOf(document.body || document.documentElement, { tidy: false }), at: 0 } : pageText(options.screen && scrollY > 50);
    out.text = text;
    out.at = at;
    const overlay = [...document.querySelectorAll(OVERLAY)].find((el) => visible(el) && el.getBoundingClientRect().width > 150 && clean(el.innerText).length > 0);
    if (overlay) out.popup = cut(textOf(overlay, { tidy: false }).text, 700);
    if (options.budget) {
      // A long article needs its text; an app or a form needs its controls.
      const budget = text.length > 6000 && !options.find ? 900 : Math.max(options.budget, Math.min(2600, 4600 - text.length));
      Object.assign(out, list({ find: options.find, screen: options.screen, budget }));
    }
    out.video = !!document.querySelector('video');
    out.next = next;
    const height = Math.max(document.documentElement.scrollHeight, 1);
    out.seen = Math.min(100, Math.round((100 * (scrollY + innerHeight)) / height));
    return out;
  }

  globalThis.kuldur = {
    ready, settle, read, mark, look, locate, press, focus, value, choose, challenge, cookies,
    changes: (options) => (begin(options), { ...changes(options.budget), next }),
    secretFocus: () => { const el = focused(); return !!el && secret(el); },
  };
})();
