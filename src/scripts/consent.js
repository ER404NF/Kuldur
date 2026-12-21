(async () => {
  // Decline non-essential cookies when a consent dialog blocks the page.
  const wanted = /^(reject all|reject|decline all|decline|deny|deny all|refuse all|only necessary|necessary only|essential only|use necessary cookies only|only essential cookies|continue without accepting|alle ablehnen|ablehnen|nur notwendige|tout refuser|refuser|rifiuta tutto|rifiuta|rechazar todo|rechazar|rejeitar tudo|weigeren|alles weigeren|odrzuć wszystko|tümünü reddet|reddet)$/i;
  const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
  for (let round = 0; round < 6; round++) {
    const buttons = [...document.querySelectorAll('button, [role=button], input[type=button], input[type=submit], a')];
    const hit = buttons.find((b) => {
      const label = clean(b.innerText || b.value || b.getAttribute('aria-label'));
      if (!wanted.test(label)) return false;
      const box = b.getBoundingClientRect();
      return box.width > 0 && box.height > 0;
    });
    if (hit) {
      hit.click();
      return clean(hit.innerText || hit.value || hit.getAttribute('aria-label'));
    }
    await new Promise((r) => setTimeout(r, 400));
  }
  return '';
})()
