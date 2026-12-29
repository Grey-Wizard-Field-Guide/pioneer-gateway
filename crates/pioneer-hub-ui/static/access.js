// One listener set for the app lifetime. Dioxus owns the open/closed state.
export function install_access() {
  document.body.classList.add('hub-readable');
  const $ = s => document.querySelector(s);
  const controls = 'button:enabled,a[href],summary,input:enabled,select:enabled,textarea:enabled,[tabindex="0"]';
  const visible = el => el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden';
  const focusables = el => [...el.querySelectorAll(controls)].filter(visible);
  const panels = [['#hubSettings','#hubMenu'],['#navToggle','#sidebar']];
  const open = id => $(id)?.getAttribute('aria-expanded') === 'true';
  document.addEventListener('click', e => {
    for (const [trigger,panel] of panels) {
      if (open(trigger) && !e.target.closest(trigger) &&
          (!e.target.closest(panel) || e.target.closest('.nav-item'))) $(trigger).click();
    }
  },true);
  const stack = [];
  document.addEventListener('keydown', e => {
    if (e.defaultPrevented) return;
    if (e.key === 'Escape') {
      for (const [trigger] of panels) {
        if (open(trigger)) {
          e.preventDefault(); e.stopImmediatePropagation();
          $(trigger).click(); $(trigger).focus(); return;
        }
      }
    }
    if (e.key !== 'Tab' || !stack.length) return;
    const dialog = stack.at(-1).node;
    const items = focusables(dialog);
    const i = items.indexOf(document.activeElement);
    if (i < 0 || (e.shiftKey ? i===0 : i===items.length-1)) {
      e.preventDefault();
      (e.shiftKey ? items.at(-1) : items[0])?.focus();
    }
  },true);
  function update(){
    const node = $('.hub-zoom') || $('#modalBox') || $('#drawerLayer.open #drawer');
    while(stack.length && (!visible(stack.at(-1).node) || (stack.at(-1).node.id==='drawer' && !$('#drawerLayer.open')))){
      const {previous} = stack.pop();
      if(previous?.isConnected && visible(previous)) previous.focus({preventScroll:true});
    }
    if (!node || node===stack.at(-1)?.node) return;
    node.setAttribute('role','dialog');
    node.setAttribute('aria-modal','true');
    if(!node.hasAttribute('aria-label'))node.setAttribute('aria-label',
      node.id==='drawer'?'Story details':node.querySelector('h2,strong')?.textContent || 'Pioneer Hub');
    for(const close of node.querySelectorAll('.close-btn'))close.setAttribute('aria-label','Close');
    const previous=document.activeElement;
    stack.push({node,previous:previous===document.body?$('#hubSettings'):previous});
    if (!node.contains(previous)) (node.querySelector('#editTitle') || focusables(node)[0])?.focus({preventScroll:true});
  }
  new MutationObserver(update).observe($('#app'),{childList:true,subtree:true,attributes:true,attributeFilter:['class']});
}
