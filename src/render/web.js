// Runs before every wallpaper page: caps its frame rate, lets RustPaper freeze
// it, and provides the audio and property hooks Lively and Wallpaper Engine
// pages expect.
(() => {
  const realRaf = window.requestAnimationFrame.bind(window);
  const queue = new Map();
  let nextId = 0, armed = false, last = 0, fps = 30, paused = false, frozen = [];

  const pump = now => {
    armed = false;
    if (paused) return;
    const step = 1000 / fps;
    if (now - last >= step - 1.5) {
      // Keeps the beat; an early frame must not bring the next one early too.
      last = Math.max(last + step, now - step);
      const due = [...queue.values()];
      queue.clear();
      for (const f of due) { try { f(now); } catch (e) { reportError(e); } }
    }
    if (queue.size) arm();
  };
  const arm = () => { if (!armed && !paused) { armed = true; realRaf(pump); } };
  window.requestAnimationFrame = f => { queue.set(++nextId, f); arm(); return nextId; };
  window.cancelAnimationFrame = id => { queue.delete(id); };

  const setPaused = on => {
    if (on === paused) return;
    paused = on;
    if (on) {
      const running = document.getAnimations().filter(a => a.playState === 'running');
      const media = [...document.querySelectorAll('video,audio')].filter(m => !m.paused);
      frozen = [...running, ...media];
      frozen.forEach(x => x.pause());
    } else {
      frozen.forEach(x => { try { x.play()?.catch?.(() => {}); } catch {} });
      frozen = [];
      arm();
    }
  };

  const tell = (hook, ...args) => {
    if (typeof window[hook] === 'function') { try { window[hook](...args); } catch (e) { reportError(e); } }
  };
  const listeners = [];
  window.wallpaperRegisterAudioListener = f => {
    listeners.push(f);
    window.chrome.webview.postMessage('audio');
  };
  window.chrome.webview.addEventListener('message', ({ data }) => {
    if (data.fps) fps = data.fps;
    if (data.style && document.documentElement) {
      const s = document.documentElement.style;
      if (data.style[0] || s.filter) s.filter = data.style[0];
      if (data.style[1] || s.transform) {
        s.transform = data.style[1];
        s.overflow = data.style[1] && 'hidden';
      }
    }
    if ('paused' in data) {
      setPaused(data.paused);
      tell('livelyWallpaperPlaybackChanged', JSON.stringify({ IsPaused: data.paused }));
    }
    if ('track' in data) tell('livelyCurrentTrack', JSON.stringify(data.track));
    if (data.system) tell('livelySystemInformation', JSON.stringify(data.system));
    if (data.property) {
      const [name, value] = data.property;
      if (window.__rustpaperProps?.engine) window.wallpaperPropertyListener?.applyUserProperties?.({ [name]: value });
      else tell('livelyPropertyListener', name, value);
    }
    if (data.audio) {
      // 64 bands become the 128 values both apps document.
      const a = data.audio;
      if (typeof livelyAudioListener === 'function') livelyAudioListener(a.flatMap(v => [v, v]));
      for (const f of listeners) f([...a, ...a]);
    }
  });
  document.addEventListener('DOMContentLoaded', () => window.chrome.webview.postMessage('loaded'));
  window.addEventListener('load', () => {
    if (typeof livelyAudioListener === 'function') window.chrome.webview.postMessage('audio');
    if (typeof livelyCurrentTrack === 'function') window.chrome.webview.postMessage('track');
    if (typeof livelySystemInformation === 'function') window.chrome.webview.postMessage('system');
    const p = window.__rustpaperProps;
    if (p?.lively && typeof livelyPropertyListener === 'function')
      for (const [k, v] of Object.entries(p.lively)) { try { livelyPropertyListener(k, v); } catch (e) { reportError(e); } }
    if (p?.engine) window.wallpaperPropertyListener?.applyUserProperties?.(p.engine);
  });
})();
