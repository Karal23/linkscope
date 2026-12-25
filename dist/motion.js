'use strict';

// Slide the underline between active options as the editor changes.
window.LinkscopeMotion = (() => {
  const root = document.documentElement;
  const reducedQuery = matchMedia('(prefers-reduced-motion: reduce)');
  const reduced = () => reducedQuery.matches;

  const chosen = (group) =>
    group.querySelector(':scope > [aria-pressed="true"], :scope > [aria-checked="true"], :scope > [aria-selected="true"]');
  function placeLens(group, instant = false) {
    const lens = group.querySelector(':scope > .seg-lens');
    if (!lens) return;
    const on = chosen(group);
    lens.hidden = !on || !on.offsetWidth;
    if (lens.hidden) return;
    const jump = instant || !lens.hasAttribute('data-placed');
    if (jump) lens.style.transition = 'none';
    lens.style.left = on.offsetLeft + 'px';
    lens.style.top = on.offsetTop + 'px';
    lens.style.width = on.offsetWidth + 'px';
    lens.style.height = on.offsetHeight + 'px';
    lens.dataset.placed = '';
    if (jump) {
      void lens.offsetWidth;
      lens.style.transition = '';
    }
  }
  const placeLenses = (scope = document) => scope.querySelectorAll('.seg-lens').forEach((l) => placeLens(l.parentElement));
  new MutationObserver((records) => {
    const groups = new Set();
    records.forEach((r) => r.target.parentElement?.querySelector(':scope > .seg-lens') && groups.add(r.target.parentElement));
    groups.forEach((g) => placeLens(g));
  }).observe(root, { subtree: true, attributes: true, attributeFilter: ['aria-pressed', 'aria-checked', 'aria-selected'] });
  addEventListener('resize', () => placeLenses());
  document.fonts?.ready.then(() => placeLenses());

  return { reduced, placeLenses };
})();
