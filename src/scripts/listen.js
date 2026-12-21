((seconds) => {
  // Record what the video says, for whisper: mono 16 kHz WAV, base64.
  const v = [...document.querySelectorAll('video')].sort((a, b) => b.clientWidth * b.clientHeight - a.clientWidth * a.clientHeight)[0];
  if (!v) return 'no video';
  window.__kuldurAudio = (async () => {
    let stream;
    try {
      stream = v.captureStream();
    } catch (e) {
      return { error: 'this site does not let its sound be recorded' };
    }
    for (let i = 0; i < 15 && !stream.getAudioTracks().length; i++) await new Promise((r) => setTimeout(r, 200));
    if (!stream.getAudioTracks().length) return { error: 'the video has no sound track' };
    const ctx = new AudioContext();
    if (ctx.state === 'suspended') await ctx.resume().catch(() => {});
    const source = ctx.createMediaStreamSource(new MediaStream(stream.getAudioTracks()));
    const tap = ctx.createScriptProcessor(4096, 1, 1);
    const chunks = [];
    tap.onaudioprocess = (e) => chunks.push(new Float32Array(e.inputBuffer.getChannelData(0)));
    source.connect(tap);
    tap.connect(ctx.destination);
    if (v.paused) await v.play().catch(() => {});
    await new Promise((r) => setTimeout(r, seconds * 1000));
    tap.disconnect();
    source.disconnect();
    const rate = ctx.sampleRate;
    await ctx.close();
    // Down to 16 kHz by averaging.
    const all = new Float32Array(chunks.reduce((n, c) => n + c.length, 0));
    let o = 0;
    for (const c of chunks) { all.set(c, o); o += c.length; }
    const step = rate / 16000;
    const count = Math.floor(all.length / step);
    const buffer = new ArrayBuffer(44 + count * 2);
    const view = new DataView(buffer);
    const text = (at, s) => { for (let i = 0; i < s.length; i++) view.setUint8(at + i, s.charCodeAt(i)); };
    text(0, 'RIFF'); view.setUint32(4, 36 + count * 2, true); text(8, 'WAVE'); text(12, 'fmt ');
    view.setUint32(16, 16, true); view.setUint16(20, 1, true); view.setUint16(22, 1, true);
    view.setUint32(24, 16000, true); view.setUint32(28, 32000, true); view.setUint16(32, 2, true); view.setUint16(34, 16, true);
    text(36, 'data'); view.setUint32(40, count * 2, true);
    let peak = 0;
    for (let i = 0; i < count; i++) {
      const from = Math.floor(i * step), to = Math.min(all.length, Math.floor((i + 1) * step));
      let sum = 0;
      for (let j = from; j < to; j++) sum += all[j];
      const s = Math.max(-1, Math.min(1, sum / Math.max(1, to - from)));
      peak = Math.max(peak, Math.abs(s));
      view.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
    }
    const bytes = new Uint8Array(buffer);
    let binary = '';
    for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return { wav: btoa(binary), seconds: count / 16000, peak };
  })();
  return 'recording';
})
