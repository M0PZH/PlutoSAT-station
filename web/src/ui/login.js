// Login: a full page when the station needs a password, and a dialog for
// "admin login" when receiving is open to everyone.
import { Modal } from 'hamui';
import { api } from '../api/rest.js';
import { el } from './util.js';

function loginForm({ title, note, onDone, autofocus = true }) {
  const pw = el('input', { class: 'ham-input', type: 'password', name: 'password', autocomplete: 'current-password', required: true, 'aria-label': 'Password' });
  const err = el('div', { class: 'ham-field-error', role: 'alert' });
  const btn = el('button', { class: 'ham-btn ham-btn-primary ham-btn-block', type: 'submit', text: 'Log in' });
  const form = el('form', { class: 'ps-login-form' }, [
    title ? el('h1', { text: title }) : null,
    note ? el('p', { class: 'ham-muted ham-text-sm', text: note }) : null,
    el('div', { class: 'ham-field' }, [el('label', { text: 'Password' }), pw]),
    err, btn,
  ]);
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    btn.disabled = true;
    err.textContent = '';
    try {
      const r = await api.login(pw.value);
      onDone(r);
    } catch (ex) {
      err.textContent = ex.status === 401 ? 'Wrong password' : ex.message;
      pw.select();
    } finally { btn.disabled = false; }
  });
  if (autofocus) queueMicrotask(() => pw.focus());
  return form;
}

/** Full-page login. Resolves with the login reply. */
export function loginPage(root) {
  return new Promise((resolve) => {
    const page = el('main', { class: 'ps-login' }, [
      el('div', { class: 'ham-panel ps-login-box' }, [
        el('div', { class: 'ps-brand' }, [el('span', { class: 'ps-logo', 'aria-hidden': 'true' }), el('b', { text: 'PlutoSAT' }), el('span', { class: 'ham-faint', text: 'QO-100 station' })]),
        loginForm({ note: 'This station needs a password. The admin password also gives access to the radio settings.', onDone: resolve }),
      ]),
    ]);
    root.replaceChildren(page);
  });
}

/** Admin login dialog. Resolves with the reply, or null when closed. */
export function adminDialog() {
  return new Promise((resolve) => {
    const dlg = el('dialog', { class: 'ham-modal ps-login-dialog' });
    let result = null;
    dlg.append(
      el('div', { class: 'ham-modal-head' }, [el('h3', { class: 'ham-modal-title', text: 'Admin login' }),
        el('button', { class: 'ham-btn ham-btn-ghost ham-btn-sm ham-btn-icon', type: 'button', 'data-ham-close': true, 'aria-label': 'Close', text: '×' })]),
      el('div', { class: 'ham-modal-body' }, [loginForm({ onDone: (r) => { result = r; m.close(); } })]),
    );
    document.body.append(dlg);
    const m = new Modal(dlg);
    m.on('close', () => { m.destroy(); dlg.remove(); resolve(result); });
    m.open();
  });
}
