'use strict';

(() => {
  const $ = (id) => document.getElementById(id);
  const form = $('notification-form');
  const fields = $('notification-fields');
  const toggles = ['enabled', 'host', 'link', 'latency', 'missing', 'quota'];
  const numbers = ['offlineSeconds', 'failureRounds', 'recoveryRounds', 'latencySeconds', 'missingSeconds'];
  let saved, dirty = false, busy = false, polling = false, testId = null;
  let linkTargets = [], mutedLinks = [];
  const el = (name) => form.elements.namedItem(name);
  const date = (at) => new Date(at).toLocaleString('en-GB', { timeZone: 'Asia/Shanghai', month: 'short', day: '2-digit', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }) + ' UTC+8';
  const text = (tag, value, className) => { const node = document.createElement(tag); node.textContent = value; if (className) node.className = className; return node; };

  async function api(method = 'GET', body, test = false) {
    const response = await window.sessionFetch('/api/v1/notifications' + (test ? '/test' : ''), {
      method, headers: { 'Content-Type': 'application/json', 'X-Linkscope-Admin': '1' },
      ...(body ? { body: JSON.stringify(body) } : {}),
    });
    const data = await response.json();
    if (!response.ok) { const error = new Error(data.error || 'Request failed. Try again.'); error.status = response.status; throw error; }
    return data;
  }

  function controls() {
    fields.disabled = busy || !saved;
    $('save-notifications').disabled = busy || !dirty;
    $('send-test').disabled = busy || dirty || !saved?.hasToken || !saved?.chatId;
    $('send-test').title = dirty ? 'Save settings first' : '';
  }

  function renderMutedLinks() {
    const select = $('mute-link');
    select.replaceChildren(new Option('Select a link to mute', ''));
    for (const target of linkTargets) {
      if (!mutedLinks.includes(target.id)) select.add(new Option(target.name, target.id));
    }
    $('muted-links').replaceChildren(...mutedLinks.map((key) => {
      const row = text('div', '', 'muted-link');
      const name = linkTargets.find((target) => target.id === key)?.name || 'Removed link · ' + key;
      const remove = text('button', 'Unmute', 'ghost-button');
      remove.type = 'button'; remove.dataset.unmute = key;
      remove.setAttribute('aria-label', 'Unmute ' + name);
      row.append(text('span', name), remove);
      return row;
    }));
  }

  function populate(cfg) {
    saved = cfg;
    mutedLinks = [...cfg.mutedLinks];
    renderMutedLinks();
    for (const key of toggles) el(key).checked = cfg[key];
    for (const key of numbers) el(key).value = cfg[key];
    el('chatId').value = cfg.chatId;
    el('topicId').value = cfg.topicId ?? '';
    el('token').value = '';
    el('token').placeholder = cfg.hasToken ? 'Saved. Leave blank to keep it.' : 'Enter bot token';
    el('maintenance').querySelector('[value="current"]')?.remove();
    if (cfg.muteUntil > Date.now()) {
      const option = new Option('Muted until ' + date(cfg.muteUntil), 'current');
      el('maintenance').add(option); el('maintenance').value = 'current';
    } else el('maintenance').value = '0';
    dirty = false;
    $('save-state').textContent = 'Settings saved';
    $('reload-notifications').hidden = true;
    controls();
  }

  function activity(data) {
    const cfg = data.settings;
    const muted = cfg.muteUntil > Date.now();
    const latest = data.deliveries.find((d) => d.status !== 'cancelled');
    const status = $('notification-status');
    status.querySelector('.island-text').textContent = !cfg.enabled ? 'Notifications off' : muted ? 'Maintenance' : latest?.status === 'failed' ? 'Delivery failed' : 'Notifications on';
    status.dataset.tone = latest?.status === 'failed' ? 'warning' : 'idle';
    $('active-count').textContent = data.active.length;
    const incidents = data.active.map((item) => {
      const row = text('article', '', 'notification-entry');
      row.append(text('strong', item.title), text('p', item.detail));
      const footer = document.createElement('footer');
      const badge = text('span', item.muted ? 'Muted' : item.suppressed ? 'Grouped with probe' : item.level >= 2 ? 'Incident' : 'Warning', 'notification-badge');
      badge.dataset.tone = item.muted || item.suppressed ? 'neutral' : 'amber';
      footer.append(badge, text('time', date(item.since)));
      row.append(footer); return row;
    });
    $('active-incidents').replaceChildren(...(incidents.length ? incidents : [text('p', 'No open incidents', 'notification-empty')]));
    const labels = { pending: 'Queued', sending: 'Sending', sent: 'Delivered', failed: 'Delivery failed', cancelled: 'Canceled' };
    const phases = { test: 'Test', alarm: 'Incident', escalation: 'Escalation', recovery: 'Recovery' };
    const deliveries = data.deliveries.map((item) => {
      const row = text('article', '', 'notification-entry');
      row.append(text('strong', item.title));
      if (item.error) row.append(text('p', item.error));
      const footer = document.createElement('footer');
      const badge = text('span', labels[item.status], 'notification-badge');
      badge.dataset.tone = item.status === 'failed' ? 'amber' : item.status === 'sent' ? 'mint' : 'neutral';
      footer.append(badge, text('span', phases[item.phase]), text('time', date(item.sent || item.created)));
      row.append(footer); return row;
    });
    $('delivery-history').replaceChildren(...(deliveries.length ? deliveries : [text('p', 'No deliveries yet', 'notification-empty')]));
    if (testId) {
      const result = data.deliveries.find((d) => d.id === testId);
      if (result) $('test-result').textContent = result.status === 'sent' ? 'Test delivered to Telegram' : result.error || labels[result.status];
    }
  }

  async function load(reset = false) {
    if (polling || busy) return;
    polling = true;
    try {
      const data = await api();
      if (busy || (saved && data.settings.revision < saved.revision)) return;
      const targetsChanged = JSON.stringify(linkTargets) !== JSON.stringify(data.linkTargets);
      linkTargets = data.linkTargets;
      if (!saved || reset) populate(data.settings);
      else if (saved.revision !== data.settings.revision) {
        if (dirty) { $('save-state').textContent = 'Settings changed in another tab'; $('reload-notifications').hidden = false; }
        else populate(data.settings);
      }
      if (targetsChanged) renderMutedLinks();
      activity(data);
    } catch (error) { $('save-state').textContent = error.message; $('reload-notifications').hidden = false; }
    finally { polling = false; }
  }

  function changed() { dirty = true; $('save-state').textContent = 'Unsaved changes'; controls(); }
  form.addEventListener('input', changed);
  $('mute-link').addEventListener('change', () => {
    const key = $('mute-link').value;
    if (!key) return;
    mutedLinks.push(key); renderMutedLinks(); changed();
  });
  $('muted-links').addEventListener('click', (event) => {
    const button = event.target.closest('[data-unmute]');
    if (!button) return;
    mutedLinks = mutedLinks.filter((key) => key !== button.dataset.unmute);
    renderMutedLinks(); changed();
  });
  form.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (busy || !dirty || !saved) return;
    const body = { revision: saved.revision, chatId: el('chatId').value.trim(), token: el('token').value.trim(), topicId: el('topicId').value ? Number(el('topicId').value) : null };
    body.mutedLinks = mutedLinks;
    for (const key of toggles) body[key] = el(key).checked;
    for (const key of numbers) body[key] = Number(el(key).value);
    body.muteUntil = el('maintenance').value === 'current' ? saved.muteUntil : Number(el('maintenance').value) ? Date.now() + Number(el('maintenance').value) * 3600000 : 0;
    busy = true; controls(); $('save-state').textContent = 'Saving';
    try { const data = await api('PUT', body); populate(data.settings); activity(data); }
    catch (error) { $('save-state').textContent = error.message; if (error.status === 409) $('reload-notifications').hidden = false; }
    finally { busy = false; controls(); }
  });
  $('send-test').addEventListener('click', async () => {
    if (busy || dirty) return;
    busy = true; controls(); $('test-result').textContent = 'Sending test';
    try { const result = await api('POST', {}, true); testId = result.id; $('test-result').textContent = 'Test queued for Telegram'; }
    catch (error) { $('test-result').textContent = error.message; }
    finally { busy = false; controls(); load(); }
  });
  $('reload-notifications').addEventListener('click', () => { if (!dirty || confirm('Discard unsaved changes and reload?')) load(true); });
  window.addEventListener('beforeunload', (event) => { if (dirty) { event.preventDefault(); event.returnValue = ''; } });
  window.LinkscopeGlyphs.fillIcons();
  load();
  setInterval(() => { if (!document.hidden) load(); }, 5000);
})();
