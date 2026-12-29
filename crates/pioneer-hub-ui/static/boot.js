const v = Date.now();
const css = document.querySelector('link[rel="stylesheet"]');
if (css) {
  css.href = './styles.css?v=' + v;
}

import('./pioneer_hub_ui.js?v=' + v)
  .then(({ default: init }) => init('./pioneer_hub_ui_bg.wasm?v=' + v))
  .catch((err) => {
    console.error('pioneer-hub-ui init failed:', err);
    const app = document.getElementById('app');
    if (app) {
      const box = document.createElement('div');
      box.className = 'boot-error';
      box.textContent = 'Failed to initialize Pioneer Hub UI: ' + String(err);
      app.replaceChildren(box);
    }
  });
