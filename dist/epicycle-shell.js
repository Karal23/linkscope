'use strict';

(() => {
  const theme = document.querySelector('#theme');
  const menu = document.querySelector('#phone-menu');
  const routesMenu = menu.querySelector('#route-list');
  const nodesMenu = menu.querySelector('#node-list');
  const overview = menu.querySelector('#overview-link');
  const live = menu.querySelector('#live-toggle');
  const admin = menu.querySelector('#admin-link');
  const notifications = menu.querySelector('#notifications-link');
  const signOut = menu.querySelector('#sign-out');
  const message = document.querySelector('#panel-status');

  function showPaper(light) {
    document.documentElement.classList.toggle('paper', light);
    theme.setAttribute('aria-pressed', String(light));
    document.querySelector('meta[name="theme-color"]').content = light ? '#f1efea' : '#080808';
  }
  try { showPaper(localStorage.getItem('linkscope-theme') === 'light'); } catch {}
  theme.addEventListener('click', () => {
    const light = !document.documentElement.classList.contains('paper');
    showPaper(light);
    if (snapshot) ink();
    try { localStorage.setItem('linkscope-theme', light ? 'light' : 'dark'); } catch {}
  });

  live.addEventListener('click', () => {
    setPaused(!paused);
    live.textContent = paused ? 'Resume updates' : 'Pause updates';
  });

  overview.addEventListener('click', () => {
    menu.close();
    navigate('');
  });
  routesMenu.addEventListener('click', event => {
    const choice = event.target.closest('button');
    if (!choice) return;
    menu.close();
    selectRoute(Number(choice.value));
  });
  nodesMenu.addEventListener('click', event => {
    const choice = event.target.closest('button');
    if (!choice) return;
    menu.close();
    navigate(choice.value);
  });

  // Keep the open list and its scroll position intact across live updates.
  function choices(group, rows, current) {
    group.hidden = !rows.length;
    const list = group.querySelector('div');
    group.querySelector('span').textContent = rows.length;
    while (list.childElementCount > rows.length) list.lastElementChild.remove();
    rows.forEach((row, i) => {
      const button = list.children[i] || list.appendChild(document.createElement('button'));
      const value = group === routesMenu ? i : row.id;
      button.value = value;
      button.textContent = row.name;
      button.setAttribute('aria-current', String(value === current));
    });
  }

  window.panelShell = {
    update(frame, routes, selected, nodeId) {
      window.LinkscopePWA.remember(frame);
      live.hidden = false;
      overview.hidden = !nodeId;
      choices(routesMenu, routes, selected);
      choices(nodesMenu, frame.nodes, nodeId);
      const viewer = frame.accessRole === 'viewer';
      admin.href = viewer ? '/login?next=admin' : '/admin';
      admin.textContent = viewer ? (frame.signedIn ? 'Admin sign-in' : 'Sign in') : 'Administration';
      notifications.hidden = viewer;
      signOut.hidden = !frame.signedIn;
    },
    status(text) {
      message.textContent = text;
      message.hidden = !text;
    },
  };
})();
