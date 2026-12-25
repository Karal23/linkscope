'use strict';

(() => {
  const { icon, fillIcons, tileIcon, country, regionNames } = window.LinkscopeGlyphs;
  const M = window.LinkscopeMotion;
  const $ = (selector, root = document) => root.querySelector(selector);
  const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
  const esc = (s) =>
    String(s ?? '').replace(
      /[&<>"']/g,
      (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c],
    );
  const groups = { nodes: 'Nodes', links: 'Links', routes: 'Routes' };
  const prefixes = { nodes: 'node', links: 'link', routes: 'route' };
  const countLabel = (n, label) => `${n} ${label}${n === 1 ? '' : 's'}`;
  const colors = [
    ['mint', 'Mint'],
    ['blue', 'Blue'],
    ['violet', 'Violet'],
    ['rose', 'Rose'],
    ['neutral', 'Gray'],
  ];
  const kinds = [
    ['agent', 'Probe', 'Reports host metrics and measures adjacent links.', 'server'],
    ['ping', 'Ping', 'A neighboring probe pings this host.', 'activity'],
    ['shared', 'Shared', 'A probe checks the shared exit over TCP. The owner reports usage.', 'links'],
    ['ingress', 'Entry', 'A neighboring probe measures this entry point.', 'router'],
  ];
  const nodeStates = { online: 'Online', offline: 'Offline', waiting: 'Waiting', ingress: 'No probe', ping: 'Ping', shared: 'Shared' };
  const linkStates = { normal: 'Healthy', degraded: 'Degraded', critical: 'Critical' };
  const phone = matchMedia('(max-width: 760px)');
  const editor = $('#editor');
  let config,
    live = null,
    access = 'local',
    group = 'nodes',
    selected = null,
    draft = null,
    returnTo = null,
    notice = null,
    errors = {},
    dirty = false,
    saving = false,
    resetUsage = false,
    bindProxy = false,
    idTouched = false,
    modeTouched = false;

  const nodeById = (id) => config.nodes.find((n) => n.id === id);
  const linkById = (id) => config.links.find((l) => l.id === id);
  const nodeName = (id) => nodeById(id)?.name || id;
  const liveNode = (id) => live?.nodes.find((n) => n.id === id);
  const liveLink = (id) => live?.links.find((l) => l.id === id);
  const targetOf = (l) => (l.observer === l.to ? l.from : l.to);
  const routesUsing = (id) => config.routes.filter((r) => r.tail.includes(id));
  const label = ([state, text]) => `<span class="state-label ${state}">${esc(text)}</span>`;
  const chip = (g, row) => `<button type="button" class="link-chip" data-open="${g}:${esc(row.id)}">${esc(row.name)}</button>`;

  function nodeStatus(n) {
    const state = liveNode(n.id)?.state || (n.kind === 'agent' ? 'waiting' : n.kind);
    return [state, nodeStates[state] || state];
  }
  function missingTarget(l, target = nodeById(targetOf(l))) {
    if (!l.mode || nodeById(l.observer)?.source !== 'system') return '';
    if (!target?.address) return 'No address';
    return l.mode === 'TCP' && !target.port ? 'No port' : '';
  }
  function linkStatus(l) {
    if (!l.mode) return ['unmeasured', 'Off'];
    const missing = missingTarget(l);
    if (missing) return ['degraded', missing];
    const s = liveLink(l.id);
    if (!s || s.pending) return ['pending', 'Pending'];
    if (s.state === 'unmeasured')
      return l.standalone || routesUsing(l.id).length ? ['pending', 'No data'] : ['unmeasured', 'Inactive'];
    return [s.state, linkStates[s.state] || 'Pending'];
  }
  function routeStatus(r) {
    if (!r.tail.length) return ['ingress', 'Direct'];
    const states = r.tail.map(linkById).filter(Boolean).map(linkStatus);
    const missing = states.find(([, text]) => text === 'No address' || text === 'No port');
    if (missing) return missing;
    const unmeasured = states.filter(([s]) => s === 'unmeasured').length;
    if (unmeasured) return ['unmeasured', `${unmeasured} untested`];
    for (const s of ['critical', 'degraded', 'pending']) {
      const hit = states.find(([state]) => state === s);
      if (hit) return hit;
    }
    return ['normal', 'Healthy'];
  }
  const statusOf = (g, row) => (g === 'nodes' ? nodeStatus : g === 'links' ? linkStatus : routeStatus)(row);
  const pathNames = (r) => [r.entry, ...r.tail.map((id) => linkById(id)?.to)].map(nodeName);
  function ago(at) {
    const s = Math.max(0, Math.round(((live?.now ?? Date.now()) - at) / 1000));
    if (s < 60) return `${s}s ago`;
    const m = Math.round(s / 60);
    if (m < 60) return `${m}m ago`;
    const h = Math.round(m / 60);
    return h < 48 ? `${h}h ago` : `${Math.round(h / 24)}d ago`;
  }
  function regionName(code) {
    try {
      return regionNames.of(code);
    } catch {
      return code;
    }
  }

  // Form widgets. Every control is keyed by the draft field it edits.
  const grid = (...fields) => `<div class="field-grid">${fields.join('')}</div>`;
  const section = (title, body, o = {}) =>
    `<section class="form-section${o.wide ? ' wide' : ''}"><h3>${title}${o.aside ? `<span class="aside" id="${o.asideId || ''}">${o.aside}</span>` : ''}</h3><div class="section-body">${body}</div></section>`;
  const errorLine = (key) => `<p class="error" id="e-${key}">${esc(errors[key] || '')}</p>`;
  function wrap(key, text, widget, o = {}) {
    const clear = o.clear
      ? `<button type="button" class="field-clear" data-set="${key}" data-value="null" aria-label="${o.clear}" title="${o.clear}"${draft[key] == null || draft[key] === '' ? ' hidden' : ''}>${icon('close')}</button>`
      : '';
    return `<div class="field${o.span ? ' span' : ''}${errors[key] ? ' invalid' : ''}" data-field="${key}">
      <label for="f-${key}">${text}</label>${o.adorn ? `<div class="adorned">${o.adorn}${widget}</div>` : widget}${clear}
      ${o.hint != null ? `<p class="hint" id="h-${key}">${o.hint}</p>` : ''}${errorLine(key)}</div>`;
  }
  function input(key, text, o = {}) {
    const value = o.value !== undefined ? o.value : draft[key];
    const attrs = [
      `id="f-${key}" name="${key}" autocomplete="off" spellcheck="false"`,
      o.number
        ? `type="number" inputmode="${o.int ? 'numeric' : 'decimal'}" min="${o.min ?? 0}" max="${o.max ?? 100000000}" step="${o.int ? 1 : 'any'}"`
        : 'type="text"',
      o.maxLength ? `maxlength="${o.maxLength}"` : '',
      o.placeholder ? `placeholder="${esc(o.placeholder)}"` : '',
      o.mono ? 'class="mono"' : '',
    ];
    return wrap(key, text, `<input ${attrs.join(' ')} value="${esc(value ?? '')}">`, o);
  }
  function select(key, text, choices, o = {}) {
    const value = String(draft[key] ?? '');
    const opts = choices
      .map(([v, t]) => `<option value="${esc(v)}"${String(v) === value ? ' selected' : ''}>${esc(t)}</option>`)
      .join('');
    return wrap(key, text, `<select id="f-${key}" name="${key}">${opts}</select>`, o);
  }
  function segmented(key, text, choices, o = {}) {
    const value = draft[key] ?? null;
    const buttons = choices
      .map(
        ([v, t, extra = {}]) =>
          `<button type="button" role="radio" aria-checked="${v === value}" data-set="${key}" data-value="${esc(JSON.stringify(v))}"${extra.disabled ? ' disabled' : ''}${extra.title ? ` title="${esc(extra.title)}"` : ''}>${t}</button>`,
      )
      .join('');
    return `<div class="field${o.span ? ' span' : ''}${errors[key] ? ' invalid' : ''}" data-field="${key}">
      <span class="label" id="l-${key}">${text}</span>
      <div class="segmented" role="radiogroup" aria-labelledby="l-${key}"><span class="seg-lens"></span>${buttons}</div>
      ${o.hint ? `<p class="hint">${o.hint}</p>` : ''}${errorLine(key)}</div>`;
  }
  function swatches(key, text) {
    const buttons = colors
      .map(
        ([v, name]) =>
          `<button type="button" role="radio" class="swatch ${v}" aria-checked="${draft[key] === v}" aria-label="${name}" title="${name}" data-set="${key}" data-value="${esc(JSON.stringify(v))}"></button>`,
      )
      .join('');
    return `<div class="field" data-field="${key}"><span class="label" id="l-${key}">${text}</span><div class="swatches" role="radiogroup" aria-labelledby="l-${key}">${buttons}</div></div>`;
  }
  const idField = () =>
    selected ? '' : input('id', 'ID', { mono: true, maxLength: 40, hint: 'Permanent ID for tokens and API calls.' });

  function flagInfo(n) {
    const code = (n.countryCode || '').toUpperCase();
    const guess = country({ ...n, countryCode: '' });
    const flags = window.LinkscopeFlagCodes || [];
    let hint = 'Two-letter code, e.g. HK, JP or US';
    if (code.length === 2) hint = flags.includes(code) ? regionName(code) : 'No flag available. Using a globe.';
    else if (!code && guess) hint = `${regionName(guess)} · Inferred`;
    return { tile: tileIcon({ ...n, countryCode: code.length === 2 ? code : '' }), hint, guess };
  }
  // A node has the same signature here and on its detail dial.
  function nodeMark(n) {
    const figure = epicyclePath(n.id, 21, 180);
    return `<svg class="sigil" viewBox="-32 -32 64 64" aria-hidden="true">
      <circle class="rim" r="29" pathLength="1"/>
      <path class="figure" d="${figure}" pathLength="1"/>
      <circle class="pivot" r="1.2"/>
    </svg>`;
  }
  function mark(g = group, row = draft) {
    if (g === 'nodes') return nodeMark(row);
    if (g === 'links') {
      return '<svg class="sigil" viewBox="-32 -32 64 64" aria-hidden="true"><circle cx="-10" r="18"/><circle cx="10" r="18" stroke-dasharray="3 4"/><circle class="pivot" r="2"/></svg>';
    }
    const count = row.tail.length + 1;
    const positions = Array.from({length:count}, (_, i) => `<circle class="pivot" cy="-24" r="3" transform="rotate(${360*i/count})"/>`);
    return `<svg class="sigil" viewBox="-32 -32 64 64" aria-hidden="true"><circle class="rim" r="24"/><circle r="14" stroke-dasharray="2 3"/>${positions.join('')}</svg>`;
  }
  const fmt = (v, p = 1) => (v == null ? '—' : Number(v).toFixed(p));
  // A link's reading as a chip: its method and live delay, or what keeps it from being measured.
  function linkChip(l, target) {
    const missing = missingTarget(l, target);
    const s = liveLink(l.id);
    const latency = s?.reading?.latency;
    const tone = missing ? 'warn' : !l.mode ? 'quiet' : s?.state === 'critical' ? 'bad' : s?.state === 'degraded' ? 'warn' : latency == null ? 'quiet' : 'ok';
    const text = missing || (!l.mode ? 'Off' : `${l.mode}${latency != null ? ` · ${fmt(latency)}<small>ms</small>` : ''}`);
    return `<span class="reading-chip ${tone}">${tone === 'warn' || tone === 'bad' ? icon('alert') : ''}${text}</span>`;
  }

  // ---------- Connections ----------
  // A node sits between the nodes that link to it and the ones it links to; each link carries its reading and who
  // measures it. Every stop and reading opens what it shows.
  function hood() {
    if (!selected) return '';
    const ups = config.links.filter((l) => l.to === selected);
    const downs = config.links.filter((l) => l.from === selected);
    if (!ups.length && !downs.length) return '<div id="hood"></div>';
    const tallest = Math.max(ups.length, downs.length);
    const H = Math.max(170, tallest * 110);
    const column = (list, x, end) =>
      list.map((l, k) => ({ l, id: l[end], x, y: H * (k + .5) / list.length }));
    const both = ups.length && downs.length;
    const U = column(ups, both ? 125 : 215, 'from');
    const D = column(downs, both ? 875 : 785, 'to');
    const me = { x: both ? 500 : ups.length ? 785 : 215, y: H / 2 };
    const curve = (a, b) => {
      const m = (a.x + b.x) / 2;
      return `M${a.x} ${a.y}C${m} ${a.y} ${m} ${b.y} ${b.x} ${b.y}`;
    };
    const target = (l) => (targetOf(l) === selected ? draft : undefined);
    const lines = [...U.map((u) => [u, me, u.l]), ...D.map((d) => [me, d, d.l])];
    const tone = (l) => {
      const st = liveLink(l.id)?.state;
      return missingTarget(l, target(l)) || st === 'degraded' ? 'warn' : st === 'critical' ? 'bad' : !l.mode ? 'quiet' : '';
    };
    const svg = `<svg viewBox="0 0 1000 ${H}" preserveAspectRatio="none" aria-hidden="true">${lines
      .map(([a, b, l]) => `<path class="hood-line ${tone(l)}" vector-effect="non-scaling-stroke" d="${curve(a, b)}"/>
        <path class="pulse" d="${l.observer === l.to ? curve(b, a) : curve(a, b)}" pathLength="1" ${liveLink(l.id)?.reading?.latency == null ? 'visibility="hidden"' : ''}/>`)
      .join('')}</svg>`;
    const dial = `<svg class="graduations" viewBox="-80 -80 160 160" aria-hidden="true">
      <circle r="78" stroke-dasharray="1 5" opacity=".38"/>
      <circle r="68" opacity=".55" class="rim" pathLength="1"/>
      <circle r="62" stroke-width="5" stroke-dasharray=".65 4.22" opacity=".54"/>
      <g class="hand"><circle cx="68" r="2.4" class="pivot"/></g>
    </svg>`;
    const stop = (p, n, current = false) => {
      const style = `left:${p.x / 10}%;top:${p.y}px`;
      const content = `${nodeMark(n)}<b>${esc(n.name)}</b>`;
      return current
        ? `<div class="hood-stop me" style="${style}">${dial}${content}</div>`
        : `<button type="button" class="hood-stop" data-open="nodes:${esc(n.id)}" style="${style}">${content}</button>`;
    };
    const chips = lines
      .map(([a, b, l]) => {
        const observer = l.mode && l.observer ? `From ${esc(nodeName(l.observer))}` : esc(l.name);
        return `<button type="button" class="hood-chip" data-open="links:${esc(l.id)}" style="left:${(a.x + b.x) / 20}%;top:${(a.y + b.y) / 2}px">${linkChip(l, target(l))}<small>${observer}</small></button>`;
      })
      .join('');
    const nodes = [...U.map((u) => stop(u, nodeById(u.id))), stop(me, draft, true), ...D.map((d) => stop(d, nodeById(d.id)))].join('');
    // Narrow screens list the same links as rows instead of the drawing.
    const rows = lines
      .map(([, , l]) => {
        const inbound = l.to === selected;
        const other = nodeById(inbound ? l.from : l.to);
        return `<li><button type="button" data-open="links:${esc(l.id)}"><span class="hood-dir">${inbound ? 'In' : 'Out'}</span>${other ? nodeMark(other) : ''}<b>${esc(nodeName(inbound ? l.from : l.to))}</b>${linkChip(l, target(l))}</button></li>`;
      })
      .join('');
    return `<section class="context-card" id="hood"><h3>Connections<span class="aside">${ups.length} in · ${downs.length} out</span></h3><div class="hood" style="height:${H}px">${svg}${nodes}${chips}</div><ul class="hood-list">${rows}</ul></section>`;
  }

  // Who measures this node is drawn in the context card; here only what is still missing is called out.
  function measuredBy() {
    const links = selected ? config.links.filter((l) => l.mode && l.observer && targetOf(l) === selected) : [];
    if (!links.length) return '<p class="hint">Ping only requires an address.</p>';
    const missing = links.map((l) => [l, missingTarget(l, draft)]).filter(([, m]) => m);
    return missing.length
      ? `<p class="hint warn">${missing.map(([l, m]) => `${esc(l.name)} (${m.toLowerCase()})`).join(', ')}. ${esc(nodeName(missing[0][0].observer))} cannot test yet.</p>`
      : `<p class="hint">Target for ${countLabel(links.length, 'link')}.</p>`;
  }
  function agentState() {
    const s = liveNode(selected);
    const state = s?.state || 'waiting';
    const pill = `<span class="beat ${state}"><span class="beat-dot"></span>${nodeStates[state] || state}</span>`;
    if (state === 'waiting') return `${pill}<span>No heartbeat yet</span>`;
    return `${pill}<span>Last heartbeat ${ago(s.last)}</span>`;
  }
  // Copy applies to the currently visible setup step.
  function terminal(steps) {
    const head =
      steps.length > 1
        ? `<div class="segmented term-tabs" role="tablist" aria-label="Probe setup"><span class="seg-lens"></span>${steps
            .map(([title], i) => `<button type="button" role="tab" data-step-to="${i}" aria-selected="${!i}">${i + 1} ${title}</button>`)
            .join('')}</div>`
        : `<span class="term-title">${steps[0][0]}</span>`;
    return `<div class="term"><header><span class="term-dots" aria-hidden="true"><i></i><i></i><i></i></span>${head}<button type="button" class="term-copy" data-copy aria-label="Copy command" title="Copy">${icon('copy')}<span>Copy</span></button></header>${steps
      .map(([, text, where], i) => `<div class="command" data-step="${i}"${i ? ' hidden' : ''}><pre><code>${esc(text)}</code></pre>${where ? `<p class="term-where">${where}</p>` : ''}</div>`)
      .join('')}</div>`;
  }
  function agentPanel() {
    if (draft.source !== 'system') return '<p class="hint">The simulator sends sample data.</p>';
    if (!selected) return '<p class="hint">Create the node to see setup commands.</p>';
    const id = selected,
      url = location.origin;
    const steps =
      access === 'local'
        ? terminal([['Run in project root', `python3 probes/agent.py --id ${id} --token-file .local-state/tokens/${id} --url ${url}`]])
        : terminal([
            ['Get token', `sudo cat /var/lib/linkscope/tokens/${id}`, 'Run on the dashboard server.'],
            [
              'Save token',
              `sudo sh -c 'umask 077; mkdir -p /etc/linkscope/tokens; cat > /etc/linkscope/tokens/${id}'`,
              'Run on the probe host. Paste the token and press Ctrl-D.',
            ],
            [
              'Start',
              `sudo sh -eu -c '
  umask 077
  file=/etc/linkscope/probe.env
  if [ -s "$file" ]; then
    sed -i -e "1iLINKSCOPE_URL=$1" -e "/^[[:blank:]]*LINKSCOPE_URL[[:blank:]]*=/d" "$file"
  else
    printf "LINKSCOPE_URL=%s\\n" "$1" > "$file"
  fi
' sh '${url}' && sudo systemctl enable linkscope-agent@${id} && sudo systemctl restart linkscope-agent@${id}`,
              'Set the dashboard URL and start the probe on its host.',
            ],
          ]) +
          '<p class="hint">The probe host needs Python 3.10+, <code>/opt/linkscope/probes</code> and <code>linkscope-agent@.service</code>. See deploy/README.md.</p>';
    const online = liveNode(id)?.state === 'online';
    return `<div class="connect"><p class="connect-state" id="agent-state">${agentState()}</p>
      <details class="commands"${online ? '' : ' open'}><summary>Setup</summary>${steps}</details></div>`;
  }

  function nodeForm() {
    const n = draft;
    const kind = kinds.find(([k]) => k === n.kind);
    const flag = flagInfo(n);
    let html = hood() + section(
      'Basics',
      grid(
        input('name', 'Name', { maxLength: 64, placeholder: 'Hong Kong exit', span: !!selected }),
        idField(),
        segmented(
          'kind',
          'Type',
          kinds.map(([v, t, , symbol]) => [v, `${icon(symbol)}${t}`]),
          { span: true, hint: kind?.[2] },
        ),
      ),
    );
    html += section(
      'Details',
      grid(
        input('place', 'Region', { maxLength: 60, placeholder: 'Hong Kong' }),
        input('provider', 'Provider', { maxLength: 64 }),
        input('role', 'Role', { maxLength: 40, placeholder: 'Transit' }),
        input('countryCode', 'Flag', {
          maxLength: 2,
          mono: true,
          placeholder: flag.guess || '',
          adorn: `<span class="flag-preview" id="flag-preview">${flag.tile}</span>`,
          hint: esc(flag.hint),
        }),
        wrap(
          'expiresOn',
          'Expiry date',
          `<input type="date" id="f-expiresOn" name="expiresOn" max="9999-12-31" value="${esc(n.expiresOn)}">`,
          { clear: 'Clear expiry date' },
        ),
        input('billingMonths', 'Term · months', { number: true, int: true, min: 1, max: 9999 * 12, clear: 'Clear billing term' }),
        swatches('tone', 'Color'),
      ),
    );
    html += section(
      'Target',
      grid(
        input('address', 'IP or hostname', { mono: true, maxLength: 253, placeholder: '203.0.113.10' }),
        input('port', 'TCP port', { number: true, int: true, min: 1, max: 65535, mono: true, placeholder: 'For TCP tests' }),
      ) + `<div id="measured-by">${measuredBy()}</div>`,
    );
    let probe = '';
    if (n.kind === 'agent') {
      const source =
        access === 'local' || n.source === 'simulated'
          ? segmented('source', 'Source', [
              ['system', 'Live'],
              ['simulated', 'Simulated'],
            ])
          : '';
      probe = section('Probe', source + `<div id="agent-panel">${agentPanel()}</div>`, { wide: true });
    }
    const directions = [
      ['both', 'Upload + download'],
      ['up', 'Upload only'],
      ['down', 'Download only'],
      ['max', 'Higher of up or down'],
      ...(n.kind === 'shared' ? [['single', 'One way (owner)']] : []),
    ];
    const current = config.usage?.[selected];
    const used = resetUsage || current == null ? n.usedGiB : Number(current.toFixed(4));
    let quota = segmented(
      '_quota',
      'Quota',
      [
        ['none', 'None'],
        ['quota', 'Monthly'],
        ['unlimited', 'Unlimited'],
      ],
      { span: true },
    );
    if (n._quota !== 'none')
      quota +=
        grid(
          n._quota === 'quota' ? input('quotaGiB', 'Quota · GiB', { number: true }) : '',
          input('usedGiB', 'Used this cycle · GiB', { number: true, value: used ?? '' }),
          select('direction', 'Counted traffic', directions),
          input('resetDay', 'Reset day · UTC', { number: true, int: true, min: 1, max: 31, placeholder: 'Manual if blank' }),
        ) +
        `<p class="hint">${n.kind === 'agent' ? 'The probe counts the selected traffic. Adjust usage as needed.' : 'Enter usage from the owner or provider.'} In shorter months, usage resets on the last day.</p>`;
    html += section('Traffic', `<div class="quota-layout">${quotaRing()}<div class="stack">${quota}</div></div>`);
    return html + probe;
  }
  // The share of this period's quota already used, as a ring like the board's host gauges.
  function quotaRing() {
    const n = draft;
    if (n._quota === 'none') return '<div id="quota-ring" hidden></div>';
    const current = config.usage?.[selected];
    const used = resetUsage || current == null ? n.usedGiB : current;
    const total = n._quota === 'quota' ? n.quotaGiB : null;
    const pct = total > 0 && used != null ? Math.min(100, (used / total) * 100) : null;
    const level = pct > 85 ? 'high' : pct > 70 ? 'mid' : '';
    const big = n._quota === 'unlimited' ? '∞' : pct == null ? '—' : `${fmt(pct, pct < 10 ? 1 : 0)}<em>%</em>`;
    const small = `${used == null ? 'Unknown' : `${fmt(used, used < 10 ? 2 : 1)} GiB`}${total ? ` / ${total} GiB` : ''}`;
    return `<div class="quota-ring" id="quota-ring"><span class="ring-gauge"><svg viewBox="0 0 44 44"><circle class="gt" cx="22" cy="22" r="18"/><circle class="gv" cx="22" cy="22" r="18" pathLength="100" stroke-dasharray="${pct == null ? 0 : Math.max(0.6, pct).toFixed(1)} 100" data-level="${level}"/></svg><b>${big}</b></span><small>${small}</small></div>`;
  }

  function linkForm() {
    const l = draft;
    const choices = config.nodes.map((n) => [n.id, n.name]);
    let html = section(
      'Basics',
      grid(
        input('name', 'Name', { maxLength: 64, placeholder: 'Hong Kong cloud' }),
        input('service', 'Service', { maxLength: 64, placeholder: 'CCN, IPLC' }),
        idField(),
      ),
    );
    const ends2 = [l.from, l.to].map(nodeById);
    let measure = segmented(
      'mode',
      'Method',
      [
        [null, 'Off'],
        ['ICMP', 'ICMP'],
        ['TCP', 'TCP'],
      ],
      { span: true },
    );
    if (l.mode) {
      const agents = ends2.filter((n) => n?.kind === 'agent');
      measure += segmented(
        'observer',
        'Measure from',
        ends2.map((n) => [n.id, `${nodeMark(n)}${esc(n.name)}`, n.kind === 'agent' ? {} : { disabled: true, title: 'No probe on this node' }]),
        { span: true },
      );
      if (!agents.length) measure += '<p class="hint warn span">Set one endpoint to Probe to enable measurements.</p>';
      else if (l.observer) {
        const t = nodeById(targetOf(l));
        const missing = missingTarget(l, t);
        const where = t.address ? `<code>${esc(t.address)}${l.mode === 'TCP' && t.port ? ':' + t.port : ''}</code>` : '';
        measure += `<div class="target-line span${missing ? ' warn' : ''}"><span class="label">Target</span>${mark('nodes', t)}<b>${esc(t.name)}</b>${where}${missing ? `<span class="missing">${missing}</span>` : ''}<button type="button" class="text-button" data-open="nodes:${esc(t.id)}">${missing ? 'Set up' : 'Edit'}</button></div>`;
      }
      measure += segmented(
        'standalone',
        'Schedule',
        [
          [false, 'In use'],
          [true, 'Always'],
        ],
        { span: true },
      );
    }
    html += section('Checks', grid(measure));
    return ends(choices) + html;
  }
  // A link's two ends face each other across the swap button, with the routes that use it and its last day below.
  function ends(choices) {
    const l = draft;
    const used = selected ? routesUsing(selected) : [];
    const saved = selected && linkById(selected);
    const end = (key, side) => {
      const n = nodeById(l[key]);
      return `<div class="end end-${key}">${n ? nodeMark(n) : ''}${select(key, side, choices)}${n?.kind === 'agent' ? '<span class="probe-tag">Probe</span>' : ''}</div>`;
    };
    let html = `<div class="ends">${end('from', 'Upstream')}<div class="swap-mid"><button type="button" class="swap" data-swap aria-label="Swap endpoints" title="Swap endpoints">${icon('swap')}</button>${selected && saved ? linkChip(saved) : ''}</div>${end('to', 'Downstream')}</div>`;
    html += `<div class="context-foot"><span class="label">Routes</span>${used.length ? used.map((r) => chip('routes', r)).join('') : '<span class="hint">No routes yet</span>'}</div>`;
    if (used.length && saved && (saved.from !== l.from || saved.to !== l.to))
      html += '<p class="hint warn">Keep each route connected when changing endpoints.</p>';
    if (selected && saved?.mode)
      html += `<div class="link-day" id="link-day" hidden><h3>Last 24 h<span class="aside" id="link-day-note"></span></h3><span class="strip" id="link-strip" role="img"></span></div>`;
    return `<section class="context-card" id="link-ends">${html}</section>`;
  }
  // The last day of a saved link, in the board's 30-minute cells. Fetched at most once a minute per link.
  const dayCache = new Map();
  async function paintLinkDay() {
    const box = $('#link-day');
    if (!box || !selected) return;
    const id = selected;
    let entry = dayCache.get(id);
    if (!entry || Date.now() - entry.at > 60000) {
      entry = { at: Date.now(), data: null };
      dayCache.set(id, entry);
      try {
        const version = liveLink(id)?.version;
        const query = new URLSearchParams({ kind: 'link', id, minutes: 1440, end: Date.now(), resolution: 'bars', ...(version == null ? {} : { version }) });
        const r = await fetch('/api/v1/history?' + query, { cache: 'no-store' });
        if (r.ok) entry.data = await r.json();
      } catch {
        // Without history the card simply leaves the day out.
      }
    }
    const strip = $('#link-strip');
    if (!strip || selected !== id || !entry.data?.points?.length) return;
    const points = entry.data.points;
    strip.innerHTML = points.map((p) => `<i class="${p.status}"></i>`).join('');
    const warned = points.filter((p) => p.status === 'amber' || p.status === 'rose').length;
    const summary = warned ? `${countLabel(warned, 'interval')} flagged` : points.every(p => p.status === 'gap') ? 'No data' : 'No issues';
    $('#link-day-note').textContent = summary;
    strip.setAttribute('aria-label', `Last 24 hours, ${summary.toLowerCase()}`);
    box.hidden = false;
  }

  // The path as the board draws it: stops in order, each hop carrying its reading, then the hops that could come
  // next as dashed stops. It runs across on wide screens and down on the phone.
  function chain() {
    const r = draft;
    const entry = nodeById(r.entry);
    const stop = (n, tag) =>
      `<li class="chain-stop">${n ? `<button type="button" class="chain-flag" data-open="nodes:${esc(n.id)}">${nodeMark(n)}</button><b>${esc(n.name)}</b>` : '<b>—</b>'}${tag ? `<small>${tag}</small>` : ''}</li>`;
    const items = [stop(entry, 'Entry')];
    let current = r.entry;
    const visited = new Set([current]);
    r.tail.forEach((id, i) => {
      const l = linkById(id);
      if (!l) return;
      const last = i === r.tail.length - 1;
      const tone = liveLink(id)?.state === 'degraded' ? ' warn' : liveLink(id)?.state === 'critical' ? ' bad' : !l.mode ? ' quiet' : '';
      items.push(
        `<li class="chain-hop${tone}"><span class="chain-line" aria-hidden="true"></span><button type="button" class="chain-chip" data-open="links:${esc(id)}">${linkChip(l)}</button><small>${esc(l.name)}${l.mode && l.observer ? ` · From ${esc(nodeName(l.observer))}` : ''}<span class="chain-state" data-link-status="${esc(id)}">${label(linkStatus(l))}</span></small>${last ? `<button type="button" class="chain-cut" data-cut="${i}" aria-label="Remove hop" title="Remove hop">${icon('close')}</button>` : ''}</li>`,
        stop(nodeById(l.to)),
      );
      visited.add(l.to);
      current = l.to;
    });
    const next = config.links.filter((l) => l.from === current && !visited.has(l.to));
    if (next.length)
      items.push(
        `<li class="chain-hop ghost"><span class="chain-line" aria-hidden="true"></span><small>${r.tail.length ? 'Next hop' : 'First hop'}</small></li><li class="chain-next">${next
          .map(
            (l) =>
              `<button type="button" class="next-hop" data-add-hop="${esc(l.id)}"><span class="next-ring">${icon('plus')}</span><b>${esc(nodeName(l.to))}</b><small>${esc(l.name)} · ${l.mode || 'Off'}</small></button>`,
          )
          .join('')}</li>`,
      );
    const newLink = creationHint('links')
      ? `<span class="hint">${creationHint('links')}</span><button type="button" class="text-button" data-start="nodes">${icon('plus')}New node</button>`
      : `<button type="button" class="text-button" data-new-link="${esc(current)}">${icon('plus')}New link from ${esc(nodeName(current))}</button>`;
    const unmeasured = r.tail.filter((id) => !linkById(id)?.mode).length;
    const notes = [
      next.length ? '' : `<span class="hint">No available links from ${esc(nodeName(current))}.</span>`,
      unmeasured ? `<span class="hint warn">Enable checks on ${countLabel(unmeasured, 'hop')} for total latency.</span>` : '',
      r.tail.length ? '' : '<span class="hint">A route with only an entry is direct.</span>',
    ].join('');
    return `<section class="context-card" id="route-path"><h3>Path<span class="aside">${r.tail.length ? countLabel(r.tail.length, 'hop') : 'Direct'}</span></h3><ol class="path-chain">${items.join('')}</ol><div class="context-foot">${notes}${newLink}</div></section>`;
  }
  function routeForm() {
    const r = draft;
    let html =
      chain() +
      section(
        'Basics',
        grid(
          input('name', 'Name', { maxLength: 64, placeholder: 'Hong Kong primary', span: !!selected }),
          idField(),
          select('entry', 'Entry', config.nodes.map((n) => [n.id, n.name]), { hint: 'Changing the entry clears all hops.' }),
          swatches('tone', 'Color'),
        ),
        { wide: !config.routeTestsEnabled },
      );
    if (config.routeTestsEnabled) {
      let test = segmented('test', 'Client test', [
        [false, 'Off'],
        [true, 'On'],
      ]);
      if (r.test) {
        test += segmented('testSource', 'Source', [
          ['system', 'Live'],
          ['simulated', 'Simulated'],
        ]);
        if (r.testSource !== 'simulated')
          test +=
            grid(
              input('testProxy', 'HTTP proxy', { mono: true, maxLength: 1024 }),
              segmented('testMode', 'Method', [
                ['http204', 'HTTP 204'],
                ['tls', 'TLS'],
              ]),
              input('testUrl', 'Target URL', { mono: true, maxLength: 1024, span: true }),
            ) + '<p class="hint">Use a proxy on this path. Saved paths restore their settings.</p>';
      }
      html += section('Route test', `<div class="stack">${test}</div>`);
    }
    return html;
  }

  function creationHint(g) {
    if (g === 'links' && config.nodes.length < 2) return 'A link needs two nodes.';
    if (g === 'routes' && !config.nodes.length) return 'Add an entry node first.';
    return '';
  }
  function setup() {
    const counts = { nodes: config.nodes.length, links: config.links.length, routes: config.routes.length };
    const steps = [
      ['nodes', 'Add nodes', 'Add each host, entry or exit as a node. Probes report status and measure links.', true],
      ['links', 'Connect nodes', 'Link two nodes and choose which endpoint runs the test.', counts.nodes >= 2],
      ['routes', 'Build routes', 'Choose an entry and add links in order. The overview shows total latency.', counts.nodes >= 1],
    ];
    const current = steps.find(([g]) => !counts[g])?.[0];
    const done = !current;
    return `<div class="setup">
      <h2>${done ? `Select a ${prefixes[group]} to edit` : 'Set up your network'}</h2>
      <ol class="setup-steps">${steps
        .map(([g, title, text, ready], i) => {
          const state = counts[g] ? 'done' : g === current ? 'current' : 'todo';
          const action =
            g === group || g === current
              ? `<button type="button" class="${g === current ? 'save-button' : 'control'}" data-start="${g}"${ready ? '' : ' disabled'}>${icon('plus')}New ${prefixes[g]}</button>`
              : '';
          return `<li class="${state}"><span class="step-num">${counts[g] ? icon('check') : i + 1}</span><div><b>${title}</b><p>${counts[g] ? countLabel(counts[g], prefixes[g]) : text}</p></div>${action}</li>`;
        })
        .join('')}</ol></div>`;
  }

  function paintEditor() {
    if (!draft) {
      editor.innerHTML = setup();
      return;
    }
    const title = draft.name || `New ${prefixes[group]}`;
    const row = selected && config[group].find((r) => r.id === selected);
    const status = row ? label(statusOf(group, row)) : '';
    const body = group === 'nodes' ? nodeForm() : group === 'links' ? linkForm() : routeForm();
    const loses = group === 'nodes' ? 'Also removes host history, usage and the probe token.' : 'Hold to delete immediately.';
    const remove = selected
      ? `<div class="hold-wrap"><button type="button" class="hold" data-delete aria-describedby="hold-note"><span class="hold-fill" aria-hidden="true"></span><span class="hold-label">${icon('trash')}Hold to delete</span></button><p class="hold-note" id="hold-note">${loses}</p></div>`
      : '';
    editor.innerHTML = `<header class="editor-head">
        <button type="button" class="icon-button phone-back" data-back aria-label="Back to list">${icon('back')}</button>
        <span class="head-mark" id="head-mark">${mark()}</span>
        <div class="head-copy"><h2 id="edit-title">${esc(title)}</h2>
          <p class="head-sub">${selected ? `<code>${esc(selected)}</code><span id="head-status">${status}</span>` : 'Draft'}</p></div>
        ${remove}
      </header><div class="editor-form">${body}</div>`;
    M.placeLenses(editor);
    markChanged();
    paintLinkDay();
  }
  function paintCategories() {
    $('#categories').innerHTML =
      '<span class="seg-lens"></span>' +
      Object.entries(groups)
        .map(
          ([id, name]) =>
            `<button type="button" role="tab" data-group="${id}" aria-selected="${group === id}">${name}<span>${config[id].length}</span></button>`,
        )
        .join('');
    M.placeLenses($('#categories'));
    $('#add-label').textContent = `New ${prefixes[group]}`;
    $('#add-item').title = `New ${prefixes[group]}`;
    const hint = creationHint(group);
    $('#add-item').disabled = !!hint;
    $('#add-hint').textContent = hint;
    $('#add-hint').hidden = !hint;
  }
  function paintList() {
    const sub = (row) =>
      group === 'nodes'
        ? [row.role, row.name === row.place ? row.provider : row.place].filter(Boolean).join(' · ')
        : group === 'links'
          ? `${nodeName(row.from)} · ${nodeName(row.to)}`
          : row.tail.length ? `${nodeName(row.entry)} · ${countLabel(row.tail.length, 'hop')}` : nodeName(row.entry);
    const draftRow =
      draft && !selected
        ? `<div class="inventory-item draft" aria-current="true" role="listitem"><span class="item-mark">${mark()}</span><span class="item-copy"><strong>${esc(draft.name || `New ${prefixes[group]}`)}</strong><small>Draft</small></span></div>`
        : '';
    const q = $('#inventory-filter').value.trim().toLowerCase();
    const rows = config[group].filter((row) => !q || `${row.name} ${row.id} ${sub(row)} ${group === 'routes' ? pathNames(row).join(' ') : ''}`.toLowerCase().includes(q));
    $('#inventory-list').innerHTML =
      draftRow +
        rows
          .map(
            (row) =>
              `<button type="button" class="inventory-item" role="listitem" data-select="${esc(row.id)}" aria-current="${selected === row.id}"><span class="item-mark">${mark(group, row)}</span><span class="item-copy"><strong>${esc(row.name)}</strong><small>${esc(sub(row))}</small></span>${label(statusOf(group, row))}</button>`,
          )
          .join('') || (draftRow ? '' : `<p class="empty-list">${q ? 'No matching' : 'No'} ${group}</p>`);
  }
  function paintMeta() {
    const agents = config.nodes.filter((n) => n.kind === 'agent');
    const online = agents.filter((n) => liveNode(n.id)?.state === 'online').length;
    const missing = config.links.map((l) => missingTarget(l));
    // The island carries the probe count first, then only the problems there are.
    const probes = agents.length ? `${online} / ${countLabel(agents.length, 'probe')} online` : 'No probes';
    const degraded = config.links.filter((l) => ['degraded', 'critical'].includes(liveLink(l.id)?.state)).length;
    const issues = [
      degraded && `<span><b>${degraded}</b> degraded</span>`,
      ...['No address', 'No port'].map((reason) => {
        const count = missing.filter((s) => s === reason).length;
        return count && `<span>${reason} <b>${count}</b></span>`;
      }),
    ].filter(Boolean);
    const meta = $('#admin-meta');
    meta.dataset.tone = !agents.length ? 'idle' : online < agents.length ? 'bad' : issues.length ? 'warn' : 'good';
    meta.innerHTML = `<div class="island-row"><span class="island-status"><span class="island-dot"></span><span class="island-text">${probes}</span></span>${issues.length ? `<span class="island-count">${issues.join('')}</span>` : ''}</div>`;
  }
  // Fields that differ from the saved item carry a dot, and the save bar names them.
  const fieldNames = {
    tail: 'Path', from: 'Upstream', to: 'Downstream', observer: 'Measure from', source: 'Source',
    _quota: 'Quota', quotaGiB: 'Quota', unlimited: 'Quota', usedGiB: 'Used this cycle', direction: 'Counted traffic',
    testSource: 'Source', testMode: 'Method', testProxy: 'HTTP proxy', testUrl: 'Target URL',
  };
  function changedKeys() {
    const saved = selected && config[group].find((r) => r.id === selected);
    if (!saved || !draft) return [];
    const base = { ...saved, _quota: saved.unlimited ? 'unlimited' : saved.quotaGiB != null ? 'quota' : 'none' };
    if (group === 'routes') base.testMode ??= 'http204';
    const same = (a, b) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null) || ((a ?? '') === '' && (b ?? '') === '');
    const keys = Object.keys(draft).filter((k) => !same(draft[k], base[k]) && !(k === 'source' && group !== 'nodes'));
    if (resetUsage && !keys.includes('usedGiB')) keys.push('usedGiB');
    return keys;
  }
  function markChanged() {
    const keys = changedKeys();
    $$('[data-field]', editor).forEach((el) => el.classList.toggle('changed', keys.includes(el.dataset.field)));
    const names = keys.map((k) => fieldNames[k] || $(`[data-field="${k}"] :is(label, .label)`, editor)?.textContent.replace(/ · .*/, '') || k);
    return [...new Set(names)];
  }
  function paintBar() {
    $('.admin-shell').inert = saving;
    $('#discard').disabled = $('#reload-config').disabled = saving;
    const isNew = !!draft && !selected;
    const show = !!draft && (dirty || isNew || !!notice);
    $('#save-bar').hidden = !show;
    document.body.classList.toggle('has-bar', show);
    if (!show) return;
    const p = $('#save-note');
    const names = isNew ? [] : markChanged();
    p.textContent = notice?.text || (isNew ? `New ${prefixes[group]}` : dirty ? (names.length ? countLabel(names.length, 'unsaved change') : 'Unsaved changes') : '');
    p.classList.toggle('error', !!notice?.error);
    $('#save-bar').classList.toggle('error', !!notice?.error);
    $('#save-what').textContent = notice ? '' : names.join(', ');
    $('#discard').textContent = isNew ? 'Cancel' : 'Discard';
    $('#discard').hidden = !isNew && !dirty;
    const conflict = !$('#reload-config').hidden;
    $('#save').textContent = saving && !conflict ? 'Saving…' : isNew ? 'Create' : 'Save';
    $('#save').disabled = saving || conflict || (!isNew && !dirty);
  }
  function paintLive() {
    if (!config) return;
    paintMeta();
    paintList();
    for (const badge of $$('[data-link-status]', editor)) {
      badge.innerHTML = label(linkStatus(linkById(badge.dataset.linkStatus)));
    }
    if (!draft || !selected) {
      if (!draft) paintEditor();
      return;
    }
    const row = config[group].find((r) => r.id === selected);
    if (row && $('#head-status')) $('#head-status').innerHTML = label(statusOf(group, row));
    if ($('#agent-state')) $('#agent-state').innerHTML = agentState();
    // Keep the pen and orbit running while refreshing individual readings.
    const context = $('.context-card', editor);
    if (!context || context.contains(document.activeElement)) return;
    if (group === 'links') {
      const chip = $('.swap-mid .reading-chip', context);
      if (chip) chip.outerHTML = linkChip(row);
      paintLinkDay();
      return;
    }
    const next = document.createElement('template');
    next.innerHTML = group === 'nodes' ? hood() : chain();
    const hops = $$('.chain-hop', context);
    $$('.chain-hop', next.content).forEach((hop, i) => { hops[i].className = hop.className; });
    for (const selector of ['.reading-chip', '.hood-line', '.pulse']) {
      const active = $$(selector, context);
      $$(selector, next.content).forEach((item, i) => {
        const old = active[i];
        if (old && item.outerHTML !== old.outerHTML) old.replaceWith(item);
      });
    }
  }
  function paintAll() {
    paintMeta();
    paintCategories();
    paintList();
    paintEditor();
    paintBar();
  }
  function note(text, error = false) {
    notice = text ? { text, error } : null;
    paintBar();
  }
  // Toasts stack in the corner and leave on their own; the newest is at the bottom.
  function toast(text, { sub = '', tone = 'ok' } = {}) {
    const stack = $('#toasts');
    const t = document.createElement('div');
    t.className = `toast ${tone}`;
    t.innerHTML = `<span class="toast-icon">${icon(tone === 'ok' ? 'check' : tone === 'bad' ? 'trash' : 'alert')}</span><b>${esc(text)}</b>${sub ? `<span>${esc(sub)}</span>` : ''}`;
    stack.append(t);
    while (stack.children.length > 3) stack.firstElementChild.remove();
    setTimeout(() => {
      t.classList.add('out');
      setTimeout(() => t.remove(), 320);
    }, 3200);
  }

  function slug(text) {
    return String(text || '')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^[^a-z]+|-+$/g, '');
  }
  function suggestId() {
    const prefix = prefixes[group];
    let base = (group === 'links' ? `${draft.from}-${draft.to}` : slug(draft.name)).slice(0, 36);
    if (!/^[a-z][a-z0-9_-]+$/.test(base) || base.startsWith('peer-') || base === 'all' || base === 'client') base = prefix;
    const taken = new Set(config[group].map((r) => r.id));
    if (base !== prefix && !taken.has(base)) return base;
    for (let i = base === prefix ? 1 : 2; ; i++) if (!taken.has(`${base}-${i}`)) return `${base}-${i}`;
  }
  function newItem(preset = {}) {
    const base = { id: '', name: '', tone: 'mint' };
    if (group === 'nodes')
      return {
        ...base,
        kind: 'agent',
        icon: 'server',
        role: '',
        place: '',
        provider: '',
        countryCode: '',
        source: 'system',
        address: '',
        port: null,
        quotaGiB: null,
        usedGiB: null,
        direction: 'both',
        resetDay: null,
        _quota: 'none',
      };
    if (group === 'links') {
      const from = preset.from || config.nodes[0].id;
      const targets = config.nodes.filter((n) => n.id !== from);
      const to = (targets.find((n) => !config.links.some((l) => l.from === from && l.to === n.id)) || targets[0]).id;
      const link = { ...base, from, to, mode: null, observer: null, service: '', standalone: false };
      const agent = [from, to].find((id) => nodeById(id)?.kind === 'agent');
      if (agent) Object.assign(link, { mode: 'ICMP', observer: agent });
      return link;
    }
    return {
      ...base,
      entry: (config.nodes.find((n) => n.kind === 'ingress') || config.nodes[0])?.id || '',
      tail: [],
      test: false,
      testSource: 'system',
      testMode: 'http204',
      testProxy: '',
      testUrl: '',
    };
  }
  function reset() {
    dirty = resetUsage = bindProxy = idTouched = modeTouched = false;
    errors = {};
    notice = null;
    $('#reload-config').hidden = true;
  }
  function openItem(id) {
    const row = id && config[group].find((r) => r.id === id);
    if (!row) return closeEditor();
    selected = id;
    draft = structuredClone(row);
    if (group === 'nodes') draft._quota = draft.unlimited ? 'unlimited' : draft.quotaGiB != null ? 'quota' : 'none';
    if (group === 'routes') draft.testMode ??= 'http204';
    reset();
    paintAll();
  }
  function startNew(preset) {
    returnTo = selected;
    selected = null;
    draft = newItem(preset);
    draft.id = suggestId();
    reset();
    paintAll();
  }
  function closeEditor() {
    selected = draft = null;
    setEditing(false);
    reset();
    paintAll();
  }
  function setEditing(on) {
    document.body.classList.toggle('editing', on);
    if (phone.matches) M.placeLenses();
  }

  function ask(title, body, ok, { danger = false, cancel = 'Cancel' } = {}) {
    const dialog = $('#confirm');
    $('#confirm-title').textContent = title;
    $('#confirm-body').innerHTML = body;
    $('#confirm-ok').textContent = ok;
    $('#confirm-ok').classList.toggle('danger', danger);
    $('#confirm-cancel').textContent = cancel || '';
    $('#confirm-cancel').hidden = !cancel;
    dialog.returnValue = '';
    dialog.showModal();
    dialog.querySelector(':focus')?.blur();
    return new Promise((resolve) =>
      dialog.addEventListener('close', () => resolve(dialog.returnValue === 'ok'), { once: true }),
    );
  }
  async function confirmDiscard() {
    if (saving) return false;
    if (!dirty) return true;
    return ask('Discard changes?', `<p>Changes to ${esc(draft.name || `New ${prefixes[group]}`)} will be lost.</p>`, 'Discard', {
      danger: true,
      cancel: 'Keep editing',
    });
  }
  async function navigate(g, id, preset) {
    if (!id && creationHint(g)) return toast(creationHint(g), { tone: 'info' });
    if (!(await confirmDiscard())) return;
    group = g;
    if (id) openItem(id);
    else startNew(preset);
    setEditing(!!draft);
    window.scrollTo({ top: 0 });
    editor.scrollTo({ top: 0 });
  }
  function references() {
    if (group === 'nodes')
      return [
        ...config.links.filter((l) => l.from === selected || l.to === selected).map((l) => ['links', l, 'Link']),
        ...config.routes.filter((r) => r.entry === selected).map((r) => ['routes', r, 'Route entry']),
      ];
    if (group === 'links') return routesUsing(selected).map((r) => ['routes', r, 'Route']);
    return [];
  }
  function showReferences(refs) {
    const saved = config[group].find((r) => r.id === selected);
    return ask(
      `${saved.name} is in use`,
      `<p>Remove these references first.</p><ul class="ref-list">${refs.map(([g, row, what]) => `<li><span>${what}</span>${chip(g, row)}</li>`).join('')}</ul>`,
      'OK',
      { cancel: '' },
    );
  }

  function validate() {
    const e = {},
      d = draft;
    if (!String(d.name || '').trim()) e.name = 'Enter a name.';
    if (!selected) {
      if (!/^[a-z][a-z0-9_-]{0,39}$/.test(d.id || '')) e.id = 'Start with a–z. Use a–z, 0–9, hyphens or underscores.';
      else if (d.id.startsWith('peer-') || d.id === 'all' || d.id === 'client') e.id = 'This ID is reserved.';
      else if (config[group].some((r) => r.id === d.id)) e.id = 'This ID is in use.';
    }
    if (group === 'nodes') {
      if (d.countryCode && !/^[A-Za-z]{2}$/.test(d.countryCode)) e.countryCode = 'Enter two letters.';
      if (!$('#f-expiresOn').validity.valid) e.expiresOn = 'Enter a valid date.';
      if (!$('#f-billingMonths').validity.valid) e.billingMonths = 'Enter a valid term in whole months.';
      if (d.port != null && !(Number.isInteger(d.port) && d.port >= 1 && d.port <= 65535)) e.port = 'Enter a port from 1 to 65535.';
      if (d._quota !== 'none') {
        if (d.resetDay != null && !(Number.isInteger(d.resetDay) && d.resetDay >= 1 && d.resetDay <= 31))
          e.resetDay = 'Enter a day from 1 to 31.';
        for (const k of ['quotaGiB', 'usedGiB'])
          if (d[k] != null && !(d[k] >= 0 && d[k] <= 1e8)) e[k] = 'Enter a value from 0 to 100,000,000.';
        if (d._quota === 'quota' && d.quotaGiB == null && !e.quotaGiB) e.quotaGiB = 'Enter a quota or select None.';
      }
    }
    if (group === 'links') {
      if (!d.from || !d.to || d.from === d.to) e.to = 'Choose two different nodes.';
      if (d.mode && !d.observer) e.observer = 'One endpoint must be a probe.';
    }
    if (group === 'routes' && !nodeById(d.entry)) e.entry = 'Select an entry.';
    return e;
  }
  function refreshErrors(all = false) {
    const found = validate();
    errors = all ? found : Object.fromEntries(Object.keys(errors).filter((k) => found[k]).map((k) => [k, found[k]]));
    $$('[data-field]', editor).forEach((el) => {
      const k = el.dataset.field;
      el.classList.toggle('invalid', !!errors[k]);
      const line = $('.error', el);
      if (line) line.textContent = errors[k] || '';
    });
    return found;
  }

  function markDirty() {
    dirty = true;
    if (notice?.error) notice = null;
    paintBar();
  }
  function pathEdited() {
    draft.testProxy = '';
    bindProxy = false;
    markDirty();
    paintEditor();
  }
  function apply(key, value, paintDelay = 0) {
    draft[key] = value;
    if (key === 'entry') {
      draft.tail = [];
      return pathEdited();
    }
    if (key === 'kind') {
      draft.source = value === 'agent' ? draft.source || 'system' : null;
      if (value !== 'shared' && draft.direction === 'single') draft.direction = 'both';
    }
    if (key === '_quota') {
      draft.unlimited = value === 'unlimited';
      if (value !== 'quota') draft.quotaGiB = null;
    }
    if (['mode', 'from', 'to'].includes(key)) {
      const agents = [draft.from, draft.to].filter((id) => nodeById(id)?.kind === 'agent');
      if (key === 'mode') modeTouched = true;
      // A new link measures by default once one end can run the probe, until the user picks a method.
      else if (!selected && !modeTouched) draft.mode = agents.length ? 'ICMP' : null;
      if (!draft.mode) draft.observer = null;
      else if (!agents.includes(draft.observer)) draft.observer = agents[0] || null;
      if (!selected && !idTouched && key !== 'mode') draft.id = suggestId();
    }
    markDirty();
    refreshErrors();
    // Commit the edit immediately; only the repaint waits for the animation.
    if (paintDelay) {
      const edited = draft;
      setTimeout(() => { if (draft === edited) paintEditor(); }, paintDelay);
    } else paintEditor();
  }

  async function readConfig() {
    const r = await window.sessionFetch('/api/v1/config', { cache: 'no-store' });
    if (!r.ok) throw new Error('Could not load settings.');
    access = r.headers.get('X-Linkscope-Access') || 'local';
    $('#sign-out').hidden = access !== 'admin';
    return r.json();
  }
  async function refreshLive() {
    try {
      const r = await fetch('/api/v1/state?trend=all', { cache: 'no-store' });
      if (r.ok) live = await r.json();
    } catch {
      // Status labels keep their last reading until the panel answers again.
    }
    paintLive();
  }
  async function save(remove = false) {
    if (saving || !draft || $('#confirm').open || !$('#reload-config').hidden) return;
    if (!remove) {
      const found = Object.keys(refreshErrors(true));
      if (found.length) {
        note(`Check ${countLabel(found.length, 'field')}`, true);
        $(`[data-field="${found[0]}"]`, editor)?.scrollIntoView({ block: 'nearest' });
        return;
      }
      const old = group === 'nodes' && selected && nodeById(selected);
      if (old?.kind === 'agent' && (draft.kind !== old.kind || draft.source !== old.source)) {
        const effect = draft.kind === 'agent'
          ? 'Use a new token for the new source. The old token will expire. Live and simulated histories stay separate.'
          : 'The token will expire and reports will stop. History retention stays the same.';
        if (!(await ask(`Change the probe for ${old.name}?`, `<p>${effect}</p>`, 'Confirm', { danger: true }))) return;
      }
    }
    const { _quota, ...item } = draft;
    item.name = item.name.trim();
    if (group === 'nodes') {
      item.unlimited = _quota === 'unlimited';
      if (_quota !== 'quota') item.quotaGiB = null;
      item.countryCode = (item.countryCode || '').toUpperCase();
      if (!item.expiresOn) delete item.expiresOn;
      if (item.billingMonths == null) delete item.billingMonths;
    }
    const payload = {
      ...config,
      resetUsage: resetUsage && !remove ? [item.id] : [],
      bindProxy: bindProxy && !remove ? [item.id] : [],
    };
    delete payload.usage;
    const rows = config[group];
    const name = config[group].find((r) => r.id === selected)?.name;
    const created = !selected;
    payload[group] = remove
      ? rows.filter((r) => r.id !== selected)
      : selected
        ? rows.map((r) => (r.id === selected ? item : r))
        : [...rows, item];
    saving = true;
    notice = null;
    paintBar();
    try {
      const r = await window.sessionFetch('/api/v1/config', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json', 'X-Linkscope-Admin': '1' },
        body: JSON.stringify(payload),
      });
      if (!r.ok) {
        const result = await r.json().catch(() => ({}));
        throw Object.assign(new Error(result.error || 'Could not save changes.'), { status: r.status });
      }
      config = await r.json();
      saving = false;
      if (!remove) openItem(item.id);
      else if (phone.matches) closeEditor();
      else openItem(config[group][0]?.id);
      toast(remove ? `Deleted ${name}` : created ? `Created ${item.name}` : `Saved ${item.name}`, {
        sub: remove ? '' : 'Probes pick up changes within seconds.',
        tone: remove ? 'bad' : 'ok',
      });
      refreshLive();
    } catch (e) {
      saving = false;
      $('.hold-wrap.done')?.classList.remove('done');
      $('#reload-config').hidden = e.status !== 409;
      note(e.message, true);
    }
    paintBar();
  }
  async function copy(button) {
    const code = $('.command:not([hidden]) code', button.closest('.term'));
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.innerHTML = `${icon('check')}<span>Copied</span>`;
      button.classList.add('copied');
      setTimeout(() => {
        button.innerHTML = `${icon('copy')}<span>Copy</span>`;
        button.classList.remove('copied');
      }, 1500);
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      getSelection().removeAllRanges();
      getSelection().addRange(range);
    }
  }

  $('#categories').addEventListener('click', async (e) => {
    const b = e.target.closest('[data-group]');
    if (!b || b.dataset.group === group || !(await confirmDiscard())) return;
    group = b.dataset.group;
    setEditing(false);
    if (phone.matches) closeEditor();
    else openItem(config[group][0]?.id);
  });
  $('#inventory-list').addEventListener('click', (e) => {
    if (e.target.closest('[data-retry-load]')) return loadConfig();
    const b = e.target.closest('[data-select]');
    if (!b) return;
    if (b.dataset.select === selected) setEditing(true);
    else navigate(group, b.dataset.select);
  });
  $('#add-item').addEventListener('click', () => config && navigate(group, null));
  editor.addEventListener('click', async (e) => {
    const t = e.target.closest(
      '[data-set],[data-swap],[data-add-hop],[data-cut],[data-open],[data-new-link],[data-back],[data-copy],[data-start],[data-step-to]',
    );
    if (!t || t.disabled) return;
    const d = t.dataset;
    if ('set' in d) {
      // Let the underline reach the new option before rearranging the fields.
      const seg = t.closest('.segmented');
      if (seg && t.getAttribute('aria-checked') !== 'true' && !M.reduced()) {
        $$('[data-set]', seg).forEach((b) => b.setAttribute('aria-checked', String(b === t)));
        apply(d.set, JSON.parse(d.value), 200);
        return;
      }
      return apply(d.set, JSON.parse(d.value));
    }
    if ('swap' in d) {
      const ends = t.closest('.ends');
      const swap = (paintDelay = 0) => {
        [draft.from, draft.to] = [draft.to, draft.from];
        apply('from', draft.from, paintDelay);
      };
      if (M.reduced() || !ends) return swap();
      ends.classList.add('swapping');
      t.animate([{ rotate: '0deg' }, { rotate: '180deg' }], { duration: 420, easing: 'cubic-bezier(0.23, 1, 0.32, 1)' });
      swap(240);
      return;
    }
    if ('stepTo' in d) {
      const term = t.closest('.term');
      $$('[data-step-to]', term).forEach((b) => b.setAttribute('aria-selected', String(b === t)));
      $$('.command', term).forEach((c) => (c.hidden = c.dataset.step !== d.stepTo));
      return;
    }
    if ('addHop' in d) {
      draft.tail.push(d.addHop);
      return pathEdited();
    }
    if ('cut' in d) {
      draft.tail = draft.tail.slice(0, Number(d.cut));
      return pathEdited();
    }
    if ('open' in d) {
      const [g, id] = d.open.split(':');
      return navigate(g, id);
    }
    if ('newLink' in d) return navigate('links', null, { from: d.newLink });
    if ('start' in d) return navigate(d.start, null);
    if ('copy' in d) return copy(t);
    if ('back' in d && (await confirmDiscard())) {
      setEditing(false);
      closeEditor();
    }
  });
  editor.addEventListener('input', (e) => {
    const el = e.target;
    const key = el.name;
    if (!key || el.tagName === 'SELECT' || !draft) return;
    let value = el.value;
    if (el.type === 'number') value = value === '' ? null : Number(value);
    const clear = el.nextElementSibling;
    if (clear?.classList.contains('field-clear')) clear.hidden = el.value === '';
    if (key === 'countryCode') {
      value = value.toUpperCase().replace(/[^A-Z]/g, '');
      if (el.value !== value) el.value = value;
    }
    draft[key] = value;
    markDirty();
    if (key === 'usedGiB') resetUsage = true;
    if (key === 'testProxy') bindProxy = true;
    if (key === 'id') idTouched = true;
    if (key === 'name') {
      $('#edit-title').textContent = value || `New ${prefixes[group]}`;
      if (!selected && !idTouched && group !== 'links') {
        draft.id = suggestId();
        $('#f-id').value = draft.id;
      }
    }
    if (key === 'countryCode' || key === 'place') {
      const flag = flagInfo(draft);
      $('#flag-preview').innerHTML = flag.tile;
      $('#h-countryCode').textContent = flag.hint;
      $('#f-countryCode').placeholder = flag.guess || '';
    }
    if (!selected && (key === 'id' || key === 'name')) $('#head-mark').innerHTML = mark();
    if (key === 'address' || key === 'port') {
      $('#measured-by').innerHTML = measuredBy();
      if ($('#hood')) $('#hood').outerHTML = hood();
    }
    if (['usedGiB', 'quotaGiB'].includes(key) && $('#quota-ring')) $('#quota-ring').outerHTML = quotaRing();
    refreshErrors();
  });
  editor.addEventListener('change', (e) => {
    if (e.target.tagName === 'SELECT' && draft) apply(e.target.name, e.target.value);
  });
  $('#save').addEventListener('click', () => save());
  $('#discard').addEventListener('click', () => {
    if (selected) return openItem(selected);
    if (phone.matches) return closeEditor();
    openItem(config[group].some((r) => r.id === returnTo) ? returnTo : config[group][0]?.id);
  });
  $('#reload-config').addEventListener('click', async () => {
    saving = true;
    paintBar();
    try {
      config = await readConfig();
      openItem(selected);
      refreshLive();
    } catch (e) {
      note(e.message, true);
    } finally {
      saving = false;
      paintBar();
    }
  });
  $('#confirm').addEventListener('click', (e) => {
    const b = e.target.closest('[data-open]');
    if (!b) return;
    e.preventDefault();
    $('#confirm').close('cancel');
    const [g, id] = b.dataset.open.split(':');
    navigate(g, id);
  });
  window.addEventListener('beforeunload', (e) => {
    if (dirty) {
      e.preventDefault();
      e.returnValue = '';
    }
  });
  setInterval(() => {
    if (config && !document.hidden) refreshLive();
  }, 10000);
  document.addEventListener('visibilitychange', () => !document.hidden && config && refreshLive());

  // Press and hold to delete. An item still in use explains why at once instead of filling.
  let holdTimer = 0;
  editor.addEventListener('pointerdown', (e) => {
    const b = e.target.closest('[data-delete]');
    if (!b || e.button || saving) return;
    const refs = references();
    if (refs.length) return showReferences(refs);
    b.setPointerCapture(e.pointerId);
    const wrap = b.closest('.hold-wrap');
    const held = draft;
    wrap.classList.add('holding');
    clearTimeout(holdTimer);
    holdTimer = setTimeout(() => {
      if (draft !== held || !b.isConnected || saving) return;
      wrap.classList.remove('holding');
      wrap.classList.add('done');
      save(true);
    }, 1200);
  });
  const letGo = (e) => {
    const wrap = e.target.closest?.('.hold-wrap');
    if (!wrap || wrap.classList.contains('done')) return;
    clearTimeout(holdTimer);
    wrap.classList.remove('holding');
  };
  ['pointerup', 'pointercancel', 'lostpointercapture'].forEach((type) => editor.addEventListener(type, letGo));
  $('#inventory-filter').addEventListener('input', () => config && paintList());

  const palette = $('#palette'),
    paletteInput = $('#palette-input'),
    paletteList = $('#palette-list');
  let paletteItems = [];
  function paletteEntries() {
    const items = [];
    for (const [g, name] of Object.entries(groups))
      config[g].forEach((row) =>
        items.push({
          group: name,
          title: row.name,
          note: g === 'nodes' ? [row.role, row.name === row.place ? row.provider : row.place].filter(Boolean).join(' · ') : g === 'links' ? `${nodeName(row.from)} · ${nodeName(row.to)}` : pathNames(row).join(' · '),
          lead: mark(g, row),
          run: () => navigate(g, row.id),
        }),
      );
    const theme = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
    items.push(
      ...Object.keys(groups).map((g) => ({ group: 'Actions', title: `New ${prefixes[g]}`, lead: icon('plus'), run: () => navigate(g, null) })),
      { group: 'Actions', title: theme === 'dark' ? 'Dark mode' : 'Light mode', lead: icon(theme === 'dark' ? 'moon' : 'sun'), run: () => $(`.board-head [data-set-theme="${theme}"]`).click() },
      { group: 'Actions', title: 'Overview', lead: icon('back'), run: () => (location.href = '/') },
    );
    return items;
  }
  function paintPalette() {
    const q = paletteInput.value.trim().toLowerCase();
    paletteItems = paletteEntries().filter((it) => !q || `${it.title} ${it.note || ''}`.toLowerCase().includes(q));
    let heading = '';
    paletteList.innerHTML = paletteItems.length
      ? paletteItems
          .map((it, i) => {
            const head = it.group !== heading ? `<h4>${(heading = it.group)}</h4>` : '';
            return `${head}<button type="button" class="pal-item" data-i="${i}"><span class="pal-lead">${it.lead}</span><span class="pal-title">${esc(it.title)}</span>${it.note ? `<span class="pal-note">${esc(it.note)}</span>` : ''}</button>`;
          })
          .join('')
      : '<p class="pal-empty">No matches</p>';
  }
  function openPalette() {
    if (palette.open || !config || phone.matches) return;
    paletteInput.value = '';
    paintPalette();
    palette.showModal();
    paletteInput.blur();
  }
  paletteInput.addEventListener('input', paintPalette);
  paletteList.addEventListener('click', (e) => {
    const el = e.target.closest('.pal-item');
    if (!el) return;
    palette.close();
    paletteItems[el.dataset.i].run();
  });
  palette.addEventListener('click', (e) => e.target === palette && palette.close());
  $('#palette-close').addEventListener('click', () => palette.close());
  $('#palette-open').addEventListener('click', openPalette);

  async function loadConfig() {
    $('#inventory-list').textContent = '';
    $('#admin-meta').textContent = 'Loading…';
    try {
      config = await readConfig();
      if (!phone.matches && config.nodes.length) openItem(config.nodes[0].id);
      else paintAll();
      refreshLive();
    } catch (e) {
      $('#admin-meta').textContent = 'Could not load settings';
      $('#inventory-list').innerHTML = `<p class="load-error" role="alert">${esc(e.message)}</p><button type="button" class="control" data-retry-load>Reload</button>`;
    }
  }
  fillIcons();
  M.placeLenses();
  loadConfig();
})();
