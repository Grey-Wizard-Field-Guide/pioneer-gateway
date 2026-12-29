function el(tag, cls, ...children) {
  const node = document.createElement(tag);
  node.className = cls;
  node.append(...children);
  return node;
}
function button(text, action, cls = '') {
  const node = el('button', cls, text);
  node.type = 'button';
  node.onclick = action;
  return node;
}
function select(name, items, current, action) {
  const node = el('select', '');
  node.setAttribute('aria-label', name);
  for (const [id, title] of items) node.add(new Option(title,id,false,id===current));
  node.onchange = () => action(node.value);
  return node;
}
function field(label,node) { return el('label','',label,node); }
const line = (...children) => el('div','pri-line',...children);
const small = text => el('span','pri-muted',text);
let current;
export function disconnect() {
  current?.dispose();
  current = null;
}
export function connect(project,open,drawer) {
  const root=document.querySelector('#priority-panel');
  if (!root) return;
  if (!current || current.project!==project || current.root!==root) {
    disconnect();
    current=panel(root,project,open);
  }
  current.sync(drawer);
}
function panel(root,project,open) {
  const api=new URL('api/priorities',document.baseURI).pathname;
  const query=new URLSearchParams({project});
  let canScore=false,kind='story',tab='open',release='open',started=false,saving=false,drawer,epic='',clear=false,done=false;
  let snapshot,serial=0,disposed=false,editing=false,lastStory,stale=true;
  const expanded=new Set();
  const status=el('div','pri-status');
  status.setAttribute('role','status');
  const body=el('div','pri-body');
  const filters=el('div','pri-line');
  const dialog=el('dialog','pri-dialog');
  const hint=small('Local browser scoring on this machine. Real owner signing moves to 0.1.5.');
  const title=line(el('h2','','Priorities'),hint);
  root.replaceChildren(title,small('4 × Value + 2 × Ease + 3 × stories freed now (up to 3). Only approved work can start.'),filters,status,body,dialog);
  function closeDialog() {
    if (dialog.open) dialog.close();
    dialog.replaceChildren();
  }
  dialog.oncancel=e=>{ e.preventDefault();closeDialog(); };
  const local={credentials:'omit',mode:'same-origin',redirect:'error',cache:'no-store'};
  function choose(set){ editing=false;set();render(); }
  function checkbox(label,on,action){
    const box=el('input','');box.type='checkbox';box.checked=on;
    box.onchange=()=>choose(()=>action(box.checked));
    return field(label,box);
  }
  function group(items,active,fn){
    return line(...items.map(([value,text])=>{
      const b=button(text,()=>choose(()=>fn(value)));
      b.setAttribute('aria-pressed',value===active);
      b.dataset.control=value;
      return b;
    }));
  }
  function render(){
    if (!snapshot||stale||disposed) return;
    const active=document.activeElement;
    const focus=active?.dataset.control || active?.getAttribute('aria-label');
    const anchor=active?.closest('.pri-card');
    const oldTop=anchor?.getBoundingClientRect().top;
    const rows=snapshot.rows;
    const unscored=r=>r.rating===null&&r.readiness!=='done';
    const waits=r=>['unknown','waiting'].includes(r.readiness);
    const ranked=r=>r.rank!=null;
    const entries=rows.filter(r=>!epic||r.epic_id===epic||kind==='epic'&&r.id===epic);
    const visible=entries.filter(r=>!clear||r.readiness==='clear');
    const missing=r=>r.children?r.children.filter(unscored).length:Number(unscored(r));
    const names=new Map();
    for(const r of rows) {
      if(kind==='epic')names.set(r.id,r.title);
      else if(r.epic_id)names.set(r.epic_id,r.epic);
    }
    const options=[['','All epics'],...names];
    filters.replaceChildren(group([['story','Stories'],['epic','Epics']],kind,x=>{
      kind=x;expanded.clear();load(true);
    }),select('Priority release',[['open','All open releases'],...snapshot.open_releases.map(([id,name])=>['id:'+id,name]),['all','All releases']],release,v=>{release=v;epic='';load(true)}),select('Epic',options,epic,v=>choose(()=>epic=v)),
    checkbox('Unblocked only',clear,x=>clear=x),checkbox('Include done',done,x=>{done=x;load(true)}),
    group([['open','All open'],['ranked','Ranked ('+visible.filter(ranked).length+')'],
      ['unscored','Unscored ('+visible.reduce((n,r)=>n+missing(r),0)+')'],
      ['waiting','Waiting ('+visible.filter(waits).length+')']],tab,v=>tab=v));
    if(stale)return;
    const list=visible.filter(r=>tab==='open'?r.readiness!=='done':tab==='ranked'?ranked(r):tab==='waiting'?waits(r):missing(r));
    body.replaceChildren();
    function section(label,items){
      if(!items.length)return;
      body.append(el('h3','pri-heading',label));
      for(const r of items)body.append(card(r));
    }
    if(tab==='open'){
      section('Highest impact first',list.filter(ranked));
      section('Unscored open backlog',list.filter(r=>!ranked(r)&&!waits(r)));
      section('Waiting',list.filter(waits));
    }else section(tab==='ranked'?'Highest impact first':tab==='waiting'?'Check prerequisites and holds':'Needs a judgment',list);
    if(!list.length)body.append(el('p','pri-heading',tab==='ranked'?'No ranked work here. Check Unscored and Waiting.':'No matching work.'));
    if(tab==='ranked'&&kind==='epic')section('Without a rank',visible.filter(r=>!ranked(r)));
    if(done)section('Done',visible.filter(r=>r.readiness==='done'));
    if(focus&&root.contains(filters)){
      const target=[...root.querySelectorAll('[data-control],select,input')].find(n=>(n.dataset.control||n.getAttribute('aria-label'))===focus);
      if(target){target.focus({preventScroll:true});if(anchor)root.scrollTop+=target.getBoundingClientRect().top-oldTop;}
    }
  }
  function story(r){
    const b=button(r.title,()=>{lastStory=b;open(r.id)},'pri-title');
    b.dataset.control='story-'+r.id;return b;
  }
  function history(r){
    const change=k=>{const v=r.history?.[k];return v?v.by+' · '+v.at+' (as reported, unauthenticated)':'History unavailable'};
    return el('div','pri-meta',small('Dependencies · '+change('depends_on')),small('Hold · '+change('blocked_reason')));
  }
  function details(r){
    const d=el('div','pri-details');
    const rating=r.rating;
    if(rating)d.append(el('p','',snapshot.goals[rating.goal_id]+' · '+(rating.rationale||'No reason supplied')),
      small('4 × '+rating.value+' + 2 × '+rating.ease+(r.rank?' + 3 × '+Math.min(3,r.unlocks_count):' · No unlock bonus')));
    if(r.retired_goal)d.append('Goal retired. Score again.');
    if(r.impact){
      for(const [k,label] of Object.entries({freed:'Freed now',direct:'Direct stories',indirect:'Further stories',direct_epics:'Direct epics',indirect_epics:'Further epics'}))
        d.append(small(label+' · '+(r.impact[k].join(', ')||'None')));
    }else d.append('Dependency path unavailable or cyclic. Counts unknown.');
    if(!r.children){
      d.append(small('Prerequisites · '+(r.prerequisites.join(', ')||'None visible')),history(r));
    }else{
      d.append(small('Freed together · '+(r.combined?(r.combined.freed.join(', ')||'None'):'Unknown')));
      for(const c of r.children.filter(c=>tab!=='unscored'||!c.rating)){
        const child=line(story(c),small(c.hold||c.readiness));
        if(canScore) child.append(editButton(c));
        d.append(child,history(c));
      }
    }
    return d;
  }
  function editButton(r){
    const b=button(r.kind==='epic'||r.score_source==='explicit'?'Edit':'Score',()=>editor(r,b));
    b.dataset.control='edit-'+r.id;return b;
  }
  function card(r){
    const main=el('article','pri-card');main.dataset.item=r.id;
    const label=r.kind==='story'?story(r):el('strong','',r.title);
    const reason=r.readiness==='waiting'?[(r.blocked_by_count?r.blocked_by_count+' prereq':''),(r.hold?'hold':'')].filter(Boolean).join(' + '):r.readiness;
    const summary=el('div','pri-summary',label,line(small(r.stage|| (r.lead_story_id?'Lead · '+r.children.find(x=>x.id===r.lead_story_id).title:r.rating?'Epic override':'No scored stories yet')),
      el('span',r.readiness==='clear'?'pri-green':'pri-warning',reason)));
    if(typeof r.hold==='string'&&r.hold)summary.append(small(r.hold));
    const rating=r.rating;
    const metrics=line(small('Value '+(rating?.value??'?')),small('Ease '+(rating?.ease??'?')),small('Frees '+(r.unlocks_count??'?')),el('strong','pri-points',r.composite_score==null?'Unranked':r.composite_score+' pts'));
    const toggle=button('Details',()=>{
      if(expanded.has(r.id))expanded.delete(r.id);else expanded.add(r.id);
      render();
    });
    toggle.dataset.control='details-'+r.id;
    toggle.setAttribute('aria-expanded',expanded.has(r.id));
    const actions=line(toggle);
    if(canScore&&r.readiness!=='done')actions.append(editButton(r));
    main.append(el('b','pri-rank',r.rank?'#'+r.rank:'·'),summary,metrics,actions);
    if(canScore&&r.readiness==='clear')main.append(inline(r));
    if(expanded.has(r.id))main.append(details(r));
    return main;
  }
  function inline(r){
    const before=r.score_source==='explicit'?r.rating:null;
    const goals=Object.entries(snapshot.goals);
    const goal=select('Goal',goals,before?.goal_id,()=>save({}));
    goal.dataset.control='goal-'+r.id;
    const controls=line(field('Goal',goal));
    controls.classList.add('pri-inline');
    for(const [fieldName,label] of [['value','Value'],['ease','Ease']]){
      const group=line(small(label));
      for(let n=1;n<=5;n++){
        const b=button(String(n),()=>save({[fieldName]:n}));
        b.dataset.control=r.id+'-'+fieldName+n;
        b.setAttribute('aria-label',label+' '+n);
        b.setAttribute('aria-pressed',String(before?.[fieldName]===n));
        group.append(b);
      }
      controls.append(group);
    }
    if(before)controls.append(button('Clear',()=>save(null)));
    async function save(change){
      if(saving||stale||disposed){goal.value=before?.goal_id||goals[0][0];return}
      saving=true;
      status.textContent='Saving…';
      const patch=change===null?{clear:true}:{value:3,ease:3,...before,goal_id:goal.value,...change};
      try{
        const res=await fetch(api+'/'+r.kind+'/'+encodeURIComponent(r.id),{...local,method:'PATCH',
          headers:{'Content-Type':'application/json','If-Match':r.rating_etag},
          body:JSON.stringify({project_id:project,by:'Local browser',...patch})});
        if(disposed)return;
        if(!res.ok&&res.status!==412)throw Error();
        await load();
        if(!stale)status.textContent=res.ok?'Saved':'Score changed elsewhere. Check the latest values.';
      }catch{goal.value=before?.goal_id||goals[0][0];status.textContent='Could not confirm save. Refresh before retrying.'}
      finally{saving=false}
    }
    return controls;
  }
  function editor(r,buttonNode){
    if(!canScore||stale)return;
    editing=true;
    const form=el('form','pri-editor',el('strong','',r.title));
    const before=r.score_source==='explicit'?r.rating:null;
    const goal=select('Goal',Object.entries(snapshot.goals),before?.goal_id,()=>{});
    const value=select('Value',['Low','Fair','Medium','Strong','High'].map((t,i)=>[String(i+1),(i+1)+' · '+t]),String(before?.value||2),preview);
    const ease=select('Ease',['Hard','Demanding','Medium','Light','Easy'].map((t,i)=>[String(i+1),(i+1)+' · '+t]),String(before?.ease||2),preview);
    const reason=el('input','');reason.maxLength=160;reason.value=before?.rationale||'';
    const output=el('output','pri-green');
    function preview(){if(r.readiness==='unknown'){output.textContent='Unknown readiness · no rank';return}output.textContent=(4*value.value+2*ease.value+(r.readiness==='clear'?3*Math.min(3,r.combined?.freed.length??r.unlocks_count):0))+' points'+(r.readiness==='clear'?'':' before readiness checks')}
    preview();
    const error=el('div','pri-warning');error.setAttribute('role','alert');
    const cancel=async()=>{editing=false;if(filters.hidden)await load(true);else render();focusEdit(r.id)};
    const save=el('button','pri-primary','Save');
    const controls=line(button('Cancel',cancel),save);
    if(before||r.retired_goal)controls.prepend(button('Clear score',()=>submit(true)));
    form.append(line(field('Goal',goal),field('Value',value),field('Ease',ease)),field('Reason (optional, visible to local readers)',reason),output,error,controls);
    form.onkeydown=e=>{if(e.key==='Escape'){e.preventDefault();e.stopPropagation();cancel()}};
    form.onsubmit=e=>{e.preventDefault();submit(false)};
    async function submit(remove){
      if(save.disabled||!canScore||!form.isConnected)return;
      const draft={project_id:project,by:'Operator',...(remove?{clear:true}:{goal_id:goal.value,value:+value.value,ease:+ease.value,rationale:reason.value})};
      save.disabled=true;
      try{
        const url=api+'/'+r.kind+'/'+encodeURIComponent(r.id);
        const res=await fetch(url,{...local,method:'PATCH',body:JSON.stringify(draft),headers:{'Content-Type':'application/json','If-Match':r.rating_etag}});
        if(disposed)return;
        if(res.status===403){editing=false;render();status.textContent='Scoring locked. Check access.';return}
        if(!form.isConnected)return;
        if(res.status===412){
          const fresh=(await (await fetch(url+'?'+query,local)).json()).data;
          const v=fresh.score_source==='explicit'?fresh.rating:null;
          error.replaceChildren('Saved elsewhere · '+(v?[v.goal_id,v.value,v.ease,v.rationale].join(' / '):'No score')+'. Your draft is above. ',
            button('Reload saved',()=>{editing=false;load(true)}),
            button('Use my draft',()=>{r.rating_etag=fresh.rating_etag;submit(remove)}));
          error.querySelector('button').focus();return;
        }
        if(res.status===400){error.textContent='Use a single line without control characters.';reason.focus();return}
        if(!res.ok)throw Error();
        editing=false;
        if(kind==='epic'&&r.kind==='story'){kind='story';expanded.clear()}
        tab=remove?'unscored':r.readiness==='clear'?'ranked':'waiting';
        await load(true);
        if(stale)return;
        const saved=snapshot.rows.find(x=>x.id===r.id);
        status.textContent=(remove?'Score cleared':'Saved')+(saved?.rank?' · Rank '+saved.rank:' · Unranked');
        focusEdit(r.id);
      }catch{error.textContent='Could not confirm save. Your draft is here. Check the connection.'}
      finally{save.disabled=false}
    }
    for(const node of root.querySelectorAll('.pri-editor'))node.remove();
    buttonNode.closest('.pri-card').append(form);goal.focus();
  }
  function focusEdit(id){
    const b=[...body.querySelectorAll('button')].find(x=>x.dataset.control==='edit-'+id);
    b?.focus();b?.scrollIntoView({block:'nearest'});
  }
  async function load(reset=false){
    if(disposed||drawer)return;
    const id=++serial;
    if(reset){stale=true;body.replaceChildren();status.textContent='Checking priorities…'}
    const params=new URLSearchParams({project,kind,include_done:String(done)});
    if(release==='open')params.set('open_only','true');else if(release!=='all')params.set('release',release.slice(3));
    try{
      const response=await fetch(api+'?'+params,local);
      if(id!==serial||disposed)return;
      const busy='Priorities unavailable. Retrying shortly…';
      if(response.status===503){status.textContent=busy;return}
      if(status.textContent===busy)status.textContent=!canScore?'No scoring goals configured for this project.':'';
      if(!response.ok)throw Error();
      const data=(await response.json()).data;
      if(id!==serial||disposed)return;
      if(release.startsWith('id:')&&!data.open_releases.some(([k])=>'id:'+k===release)){release='open';return load(true)}
      if(!stale&&!filters.hidden&&data.snapshot_revision===snapshot?.snapshot_revision)return;
      if(editing){
        status.textContent='Work changed. Refresh to see current ranks.';
        for(const node of body.querySelectorAll('.pri-card')) {
          if(!node.querySelector('.pri-editor'))node.hidden=true;
          else for(const child of node.children)if(!child.matches('.pri-editor'))child.hidden=true;
        }
        filters.hidden=true;
        return;
      }
      filters.hidden=false;
      snapshot=data;stale=false;
      canScore=!!Object.keys(data.goals).length;
      status.textContent=!canScore?'No scoring goals configured for this project.':'';
      render();
    }catch{
      if(id!==serial||disposed)return;
      stale=true;canScore=false;editing=false;closeDialog();
      body.replaceChildren();filters.replaceChildren();status.replaceChildren('Priorities unavailable. ',button('Retry',()=>load(true)));
    }
  }
  const refresh=()=>load();
  window.addEventListener('online',refresh);
  const timer=setInterval(refresh,10000);
  return {root,project,sync(shown){
    const returning=drawer&&!shown;
    drawer=shown;
    if(!started){started=true;load(true)}
    else if(returning){lastStory?.focus({preventScroll:true});load()}
  },dispose(){disposed=true;canScore=false;serial++;clearInterval(timer);window.removeEventListener('online',refresh);closeDialog()}};
}
