(async (action, seconds) => {
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const stamp = (s) => {
    s = Math.max(0, Math.floor(s || 0));
    const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), x = s % 60;
    return (h ? h + ':' + String(m).padStart(2, '0') : m) + ':' + String(x).padStart(2, '0');
  };
  const youtube = /(^|\.)youtube\.com$/.test(location.hostname);
  const biggest = () => [...document.querySelectorAll('video')].sort((a, b) => b.clientWidth * b.clientHeight - a.clientWidth * a.clientHeight)[0];
  let v = biggest();
  // Video sites build the player after the page loads.
  for (let i = 0; i < 40 && !v; i++) { await wait(200); v = biggest(); }
  if (!v) return { found: false };
  for (let i = 0; i < 20 && !(v.duration > 0); i++) await wait(150);
  if (action === 'play') {
    try { await v.play(); } catch (e) { v.muted = true; await v.play().catch(() => {}); }
  } else if (action === 'pause') {
    v.pause();
  } else if (action === 'seek') {
    v.currentTime = Math.max(0, Math.min(seconds || 0, v.duration || seconds || 0));
    await wait(400);
  }
  let transcript = null;
  async function fromYouTube() {
    const id = new URL(location.href).searchParams.get('v') || (location.pathname.match(/\/shorts\/([^/?]+)/) || [])[1];
    let pr = window.ytInitialPlayerResponse;
    if (!pr || (id && pr.videoDetails && pr.videoDetails.videoId !== id)) {
      try {
        const html = await (await fetch(location.href, { credentials: 'include' })).text();
        const m = html.match(/ytInitialPlayerResponse\s*=\s*(\{.+?\})\s*;\s*(?:var\s|<\/script)/s);
        if (m) pr = JSON.parse(m[1]);
      } catch (e) {}
    }
    const tracks = (pr && pr.captions && pr.captions.playerCaptionsTracklistRenderer && pr.captions.playerCaptionsTracklistRenderer.captionTracks) || [];
    if (tracks.length) {
      const en = (t) => (t.languageCode || '').startsWith('en');
      const pick = tracks.find((t) => en(t) && t.kind !== 'asr') || tracks.find(en) || tracks[0];
      try {
        const body = await (await fetch(pick.baseUrl + '&fmt=json3', { credentials: 'include' })).text();
        if (body) {
          const lines = (JSON.parse(body).events || [])
            .filter((e) => e.segs)
            .map((e) => '[' + stamp(e.tStartMs / 1000) + '] ' + e.segs.map((s) => s.utf8).join('').replace(/\n/g, ' ').trim())
            .filter((l) => l.length > 10);
          if (lines.length) return { text: lines.join('\n'), source: 'YouTube captions, ' + ((pick.name && pick.name.simpleText) || pick.languageCode) };
        }
      } catch (e) {}
    }
    // The page's own transcript panel.
    const expand = document.querySelector('#description-inline-expander #expand, tp-yt-paper-button#expand');
    if (expand) { expand.click(); await wait(400); }
    const button = document.querySelector('ytd-video-description-transcript-section-renderer button, button[aria-label*="transcript" i]');
    if (button) {
      button.click();
      for (let i = 0; i < 25; i++) {
        await wait(300);
        const segs = document.querySelectorAll('ytd-transcript-segment-renderer, transcript-segment-view-model');
        if (segs.length) return { text: [...segs].map((s) => s.innerText.replace(/\s*\n\s*/g, ' ').trim()).join('\n'), source: 'YouTube transcript panel' };
      }
    }
    return null;
  }
  async function fromTracks() {
    for (const t of v.querySelectorAll('track[src]')) {
      if (t.kind && !/subtitles|captions/.test(t.kind)) continue;
      try {
        const vtt = await (await fetch(t.src)).text();
        const lines = vtt.split(/\r?\n/).filter((l) => l && !/-->/.test(l) && !/^WEBVTT/.test(l) && !/^\d+$/.test(l) && !/^NOTE\b/.test(l));
        if (lines.length) return { text: lines.join('\n'), source: 'subtitle track ' + (t.label || t.srclang || '') };
      } catch (e) {}
    }
    for (const tt of v.textTracks || []) {
      if (tt.cues && tt.cues.length) return { text: [...tt.cues].map((c) => '[' + stamp(c.startTime) + '] ' + c.text).join('\n'), source: 'text track' };
    }
    return null;
  }
  if (action === 'transcript') transcript = (youtube ? await fromYouTube() : null) || (await fromTracks());
  const about = youtube
    ? (document.querySelector('#description-inline-expander, #description') || {}).innerText || ''
    : (document.querySelector('meta[name="description"]') || {}).content || '';
  const title = youtube
    ? ((document.querySelector('h1.ytd-watch-metadata, h1.title') || {}).innerText || document.title)
    : document.title;
  const box = v.getBoundingClientRect();
  return {
    found: true,
    title: (title || '').trim(),
    time: stamp(v.currentTime),
    duration: v.duration > 0 && isFinite(v.duration) ? stamp(v.duration) : 'live or unknown',
    paused: v.paused,
    muted: v.muted,
    about: (about || '').trim().slice(0, 1500),
    transcript,
    x: box.left + box.width / 2,
    y: box.top + box.height / 2,
  };
})
