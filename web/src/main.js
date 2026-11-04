// Entry point: theme, session check, then the login page or the station.
import 'hamui/css';          // HamUI core styles (vite.config.js)
import 'hamui/css/video';    // VideoPanel
import 'hamui/css/decodes';  // DecodeList (FT8 / FT4)
import 'hamui-dashboard/css';
import './css/app.css';
import { theme } from 'hamui';
import { api } from './api/rest.js';
import { loginPage } from './ui/login.js';
import { startApp } from './ui/app.js';
import { el } from './ui/util.js';

try { const t = localStorage.getItem('plutosat-theme'); if (t) theme.set(t); } catch { /* storage blocked */ }

async function boot() {
  const root = document.getElementById('app');
  let session;
  for (let attempt = 0; ; attempt++) {
    try { session = await api.session(); break; } catch (err) {
      root.replaceChildren(el('main', { class: 'ps-login' }, [el('div', { class: 'ham-panel ps-login-box' }, [
        el('b', { text: 'PlutoSAT' }), el('p', { class: 'ham-muted', text: `Cannot reach the station: ${err.message}. Retrying…` })])]));
      await new Promise((r) => setTimeout(r, Math.min(10000, 1000 * 2 ** attempt)));
    }
  }
  if (session.role === 'none') {
    const r = await loginPage(root);
    session = { ...session, role: r.role };
  }
  await startApp(root, session);
}

boot();
