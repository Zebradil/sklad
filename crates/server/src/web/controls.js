(() => {
  const root = document.documentElement;
  const store = (key, value) => {
    try { value ? localStorage.setItem(key, value) : localStorage.removeItem(key); } catch (e) {}
  };

  // Theme (system, light, dark) and full-width switches, hidden without script.
  const controls = document.querySelector('.sidebar .controls');
  if (controls) {
    const wide = controls.querySelector('#wide-toggle');
    const sync = () => {
      const theme = root.dataset.theme || '';
      for (const b of controls.querySelectorAll('[data-theme-choice]')) {
        b.setAttribute('aria-pressed', b.dataset.themeChoice === theme);
      }
      wide.setAttribute('aria-pressed', root.hasAttribute('data-wide'));
    };
    controls.addEventListener('click', (e) => {
      const button = e.target.closest('button');
      if (!button) return;
      if (button === wide) {
        store('wide', root.toggleAttribute('data-wide') ? '1' : '');
      } else {
        const theme = button.dataset.themeChoice;
        if (theme) root.dataset.theme = theme; else delete root.dataset.theme;
        store('theme', theme);
      }
      sync();
    });
    controls.hidden = false;
    sync();
  }

  // The phone menu is the sidebar shown by :target. Escape or a tap outside
  // it closes it; `_` names no element, so the page does not scroll.
  const nav = document.getElementById('nav');
  const closeMenu = () => { if (location.hash === '#nav') location.replace('#_'); };
  document.addEventListener('click', (e) => {
    if (nav && !nav.contains(e.target) && !e.target.closest('[href="#nav"]')) closeMenu();
  });

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { closeMenu(); return; }
    // "/" jumps to search unless the user is already typing somewhere.
    if (e.key !== '/' || e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.target.closest('input, textarea, select, [contenteditable]')) return;
    const query = document.querySelector('main .search input') || document.querySelector('.sidebar .search input');
    if (!query) return;
    e.preventDefault();
    if (getComputedStyle(nav).visibility === 'hidden') location.hash = 'nav';
    query.focus();
    query.select();
  });

  // Mark the outline entry of the section being read.
  const toc = document.querySelector('.toc');
  if (toc) {
    const links = [...toc.querySelectorAll('a[href^="#"]')];
    const targets = links
      .map((a) => [a, document.getElementById(decodeURIComponent(a.hash.slice(1)))])
      .filter(([, h]) => h);
    let queued = false;
    const update = () => {
      queued = false;
      let current = targets[0];
      for (const pair of targets) {
        if (pair[1].getBoundingClientRect().top < 96) current = pair; else break;
      }
      for (const [a] of targets) {
        if (current && a === current[0]) a.setAttribute('aria-current', 'location');
        else a.removeAttribute('aria-current');
      }
    };
    addEventListener('scroll', () => { if (!queued) { queued = true; requestAnimationFrame(update); } }, { passive: true });
    update();
  }
})();
