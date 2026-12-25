'use strict';

(() => {
  const key = 'linkscope-theme';
  let choice;
  try {
    choice = localStorage.getItem(key);
  } catch {
    // Embedded previews can disable local storage.
  }

  function applyTheme() {
    const theme = choice === 'light' ? 'light' : 'dark';
    document.documentElement.dataset.theme = theme;
    document.querySelector('meta[name="theme-color"]').content = theme === 'dark' ? '#080808' : '#f1efea';
    document.querySelectorAll('[data-set-theme]').forEach((button) => {
      button.dataset.setTheme = theme === 'dark' ? 'light' : 'dark';
      button.setAttribute('aria-pressed', String(theme === 'light'));
    });
  }

  applyTheme();
  document.addEventListener('DOMContentLoaded', applyTheme);
  document.addEventListener('click', (event) => {
    const button = event.target.closest('[data-set-theme]');
    if (!button) return;
    choice = button.dataset.setTheme;
    applyTheme();
    try {
      localStorage.setItem(key, choice);
    } catch {
      // The selection still applies to the open page.
    }
  });
})();
