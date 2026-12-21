(() => {
  const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const real = (href) => {
    try {
      const u = new URL(href, location.href);
      if (/duckduckgo\.com$/.test(u.hostname) && u.pathname.startsWith('/l/')) {
        const t = u.searchParams.get('uddg');
        if (t) return t;
      }
      if (/(^|\.)google\.[a-z.]+$/.test(u.hostname) && u.pathname === '/url') {
        const t = u.searchParams.get('q') || u.searchParams.get('url');
        if (t) return t;
      }
      if (/(^|\.)bing\.com$/.test(u.hostname) && u.pathname.startsWith('/ck/')) return '';
      return u.href;
    } catch (e) {
      return '';
    }
  };
  const isSearch = /(^|\.)duckduckgo\.com$/.test(location.hostname);
  const out = { url: location.href, title: document.title, results: [], links: [], text: '', video: !!document.querySelector('video') };
  if (isSearch) {
    for (const r of document.querySelectorAll('.result, [data-testid="result"], article[data-nrn="result"]')) {
      const a = r.querySelector('a.result__a, a[data-testid="result-title-a"], h2 a');
      if (!a) continue;
      const href = real(a.href);
      if (!/^https?:/.test(href) || /duckduckgo\.com$/.test(new URL(href).hostname)) continue;
      if (r.classList.contains('result--ad') || r.querySelector('.badge--ad')) continue;
      const snip = r.querySelector('.result__snippet, [data-result="snippet"], [data-testid="result-snippet"]');
      out.results.push({ title: clean(a.innerText), url: href, snippet: clean(snip ? snip.innerText : '').slice(0, 300) });
      if (out.results.length >= 10) break;
    }
  }
  const root = document.querySelector('article, main, [role=main]');
  const body = document.body ? document.body.innerText : '';
  const main = root ? root.innerText : '';
  out.text = (main.length > 600 ? main : body).replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
  // Where the screen is: the first text near the top of the view, found in the page text.
  out.at = 0;
  if (scrollY > 50) {
    for (const y of [90, 160, 240, 320]) {
      const hit = document.elementFromPoint(innerWidth / 2, y);
      const probe = hit ? clean(hit.innerText || hit.textContent).slice(0, 40) : '';
      if (probe.length < 12) continue;
      const found = out.text.replace(/\s+/g, ' ').indexOf(probe);
      if (found > 0) {
        // Map back from the squeezed text to the real one, roughly.
        out.at = Math.min(found + (out.text.slice(0, found).match(/\s{2,}/g) || []).join('').length, out.text.length);
        break;
      }
    }
  }
  const here = location.href.split('#')[0];
  const seen = new Set(out.results.map((r) => r.url));
  for (const a of document.querySelectorAll('a[href]')) {
    const href = real(a.href);
    if (!/^https?:/.test(href) || seen.has(href) || href.split('#')[0] === here) continue;
    if (isSearch && /duckduckgo\.com$/.test(new URL(href).hostname)) continue;
    const label = clean(a.innerText || a.getAttribute('aria-label') || a.title);
    if (!label || label.length < 3) continue;
    const box = a.getBoundingClientRect();
    if (box.width === 0 && box.height === 0) continue;
    seen.add(href);
    out.links.push({ label: label.slice(0, 90), url: href });
    if (out.links.length >= 40) break;
  }
  const height = Math.max(document.documentElement.scrollHeight, 1);
  out.seen = Math.min(100, Math.round((100 * (scrollY + innerHeight)) / height));
  return out;
})()
