// Native dialogs keep focus in one pane. Decisions are planning records.
const sessions = new Map();
// Let the native modal handle Tab instead of the underlying drawer's trap.
window.addEventListener('keydown',e=>{
  if(e.target.closest?.('dialog.wf-dialog') && e.key==='Tab')e.stopPropagation();
},true);
function node(tag, ...children) {
  const n = document.createElement(tag);
  n.append(...children);
  return n;
}
function button(label, click) {
  const n = node('button',label);
  n.type='button';
  n.onclick=e=>{e.stopPropagation();click()};
  return n;
}
function field(parent, name, options) {
  const input=node(options?'select':'input');
  for(const [id,title] of options||[])input.add(new Option(title,id));
  parent.append(node('label',name,input));
  return input;
}
const pairs = a=>a.map(v=>[v,v]);
function trial(parent,story) {
  const steps=story.request?.gate==='Test' ? story.request.test_steps : story.history.findLast(r=>r.kind==='delivery' && r.test_steps?.length)?.test_steps;
  if(!steps)return;
  parent.append(node('strong','Try it on Test · Unverified instructions'));
  for(let i=0;i<steps.length;i+=2)parent.append(node('p',steps[i],' → ',steps[i+1]));
}
export function unmount(root){
  sessions.get(root)?.close();
  sessions.delete(root);
}
export function mount(root,project,id,model,action){
  const host=document.getElementById(root);
  if(!host)return;
  const previous=sessions.get(root);
  if(previous?.host===host&&previous.model===model&&previous.id===id)return;
  unmount(root);
  const {stories,roster,epics,releases,components}=JSON.parse(model);
  const entries=Object.entries(stories);
  const choices=entries.filter(([k,x])=>k!==id&&!x.retired).map(([k,x])=>[k,x.release+' · '+x.title]);
  const story=stories[id];
  const notice=node('span');
  notice.role='status';
  let modal,disposed=false;
  const focus=host.contains(document.activeElement)?document.activeElement.textContent:null;
  host.replaceChildren();
  host.tabIndex=-1;
  sessions.set(root,{host,model,id,close(){
    disposed=true;
    if(modal)modal.close();
    host.replaceChildren();
  }});
  function dialog(label,target,kind,saveLabel,form,owner=false){
    const current=stories[target];
    const d=node('dialog');
    modal=d;
    d.className='wf-dialog';
    d.setAttribute('aria-label',label);
    const returnTo=document.activeElement;
    d.append(node('h2',label));
    if(current)d.append(node('strong',current.title),node('p',current.summary));
    const payload=form(d,current);
    if(owner)d.append(node('p','Local planning only. The configured owner name does not verify who made this record.'));
    const error=node('p');
    error.role='alert';
    const cancel=button('Cancel',()=>d.close());
    const save=button(saveLabel,async()=>{
      save.disabled=true;
      error.textContent='';
      const data=payload();
      try{
        const send=async(path,body,extra={})=>{
          const targetUrl=new URL('api/'+path,document.baseURI);
          const res=await fetch(targetUrl.pathname+targetUrl.search,{method:'POST',credentials:'omit',mode:'same-origin',redirect:'error',cache:'no-store',
            headers:{'Content-Type':'application/json',...extra},
            body:body?JSON.stringify(body):null});
          if(!res.ok)throw Error((await res.json().catch(()=>null))?.error||'Check access and refresh before retrying.');
        };
        if(disposed||!d.open)return;
        const meta={project_id:project,by:'Local user'};
        if(kind==='new')await send('stories',{...meta,...data});
        else if(kind==='task')await send('tasks',{...meta,kind:'work',...data});
        else await send('workflow/stories/'+encodeURIComponent(target),{...meta,kind,...data},{'If-Match':JSON.stringify(current.revision)});
        if(disposed)return;
        d.close();
        notice.textContent=kind==='decision'?'Recorded. No release action.':'Saved';
        action('');
      }catch(e){error.textContent=e.message;save.disabled=false}
    });
    d.append(error,node('footer',cancel,save));
    d.onkeydown=e=>{if(e.key==='Escape'){e.preventDefault();e.stopPropagation();d.close()}};
    d.onclose=()=>{
      d.remove();
      if(returnTo.isConnected)returnTo.focus({preventScroll:true});
    };
    document.body.append(d);
    d.showModal();
    cancel.focus({preventScroll:true});
  }
  function decide(sid){
    dialog('Record a decision',sid,'decision','Record decision',(d,x)=>{
      const r=x.request;
      d.append(node('p',r.gate+' · '+x.release+' · '+r.boundaries),node('p','Current plan · '+x.plan.title));
      d.append(button('Read plan',()=>{d.close();action('doc:'+x.plan.id)}));
      if(r.gate==='Test')trial(d,x);
      d.append(node('p','Recorded only. This cannot advance a gate or run a release. Real owner signing moves to 0.1.5.'));
      const choice=field(d,'Decision',pairs(['Hold','Request changes','Approve']));
      return ()=>({choice:choice.value});
    },true);
  }
  if(!id){
    const waiting=entries.filter(([,x])=>x.request);
    const lane=node('div',node('strong','Waiting on Owner · '+waiting.length));
    lane.className='wf-row';
    for(const [k,x] of waiting){
      const item=button(x.request.gate+' · '+x.title,()=>decide(k));
      item.className='wf-wait';
      lane.append(item);
    }
    const add=node('details',node('summary','One story or a task?'));
    add.append(node('p','Check for the outcome first. Add a task for work that belongs to an existing story.'),
      button('Add a task',()=>dialog('Add a task','','task','Add task',d=>{
        const parent=field(d,'Existing story',choices),title=field(d,'Task');
        return ()=>({story_id:parent.value,title:title.value});
      })),
      button('New outcome',()=>dialog('New outcome','','new','Create story',d=>{
        const title=field(d,'Title'),summary=field(d,'Outcome in one sentence'),epic=field(d,'Epic',epics),release=field(d,'Release',releases);
        const component=field(d,'Component',components);
        const task=field(d,'First task (optional)');
        return ()=>({title:title.value,summary:summary.value,component_ids:[component.value],epic_id:epic.value,release_id:release.value,tasks:task.value?[{title:task.value}]:[]});
      })));
    host.append(lane,add,notice);
  }else if(story){
    const buttons=node('div');
    buttons.className='wf-row';
    if(story.retired){
      host.append(node('strong','Retired · Original results retained'),button('Open replacement',()=>action(story.retired)),
        button('Reverse retirement',()=>dialog('Return to board',id,'reverse','Restore story',()=>()=>({}),true)));
    }else{
      if(story.plan)buttons.append(button('Open current plan',()=>action('doc:'+story.plan.id)));
      if(story.plans.length)buttons.append(button(story.plan?'Change plan':'Pin plan',()=>dialog('Pin current plan',id,'pin','Pin plan',d=>{
        const doc=field(d,'Active document',story.plans.map(x=>[x.id,x.title]));
        return ()=>({doc:doc.value});
      },true)));
      if(story.request)buttons.append(button('Waiting on Owner · '+story.request.gate,()=>decide(id)));
      else if(story.plan && story.stage!=='done')buttons.append(button('Ask owner',()=>dialog('Request a decision',id,'request','Request decision',d=>{
        const gate=field(d,'Gate',pairs(story.stage==='on_test'?['Test','Design']:['Design']));
        const bounds=field(d,'Scope and limits');
        return ()=>({gate:gate.value,boundaries:bounds.value});
      })));
      host.append(buttons);
      trial(host,story);
      const actions=node('div',button('Add delivery note',()=>dialog('Delivery update',id,'delivery','Save note',d=>{
        const notes=field(d,'What changed?'),step=field(d,'Try it on Test (optional)'),expect=field(d,'Expected result');
        return ()=>({delivery_notes:notes.value,test_steps:step.value||expect.value?[step.value,expect.value]:[]});
      })));
      actions.className='wf-row';
      if(roster?.independent.length&&story.plan)actions.append(button('Review claim',()=>dialog('Review claim',id,'claim','Record review claim',d=>{
        d.append(node('p','Claim only · Verification pending'),node('p','Plan · '+story.plan.title));
        const reviewer=field(d,'Independent reviewer',pairs(roster.independent)),builder=field(d,'Implementer'),ref=field(d,'Evidence reference');
        if(roster.supporting.length)d.append(node('p','Supporting only · '+roster.supporting.join(', ')));
        return ()=>({reviewer:reviewer.value,implementer:builder.value,reference:ref.value});
      })));
      actions.append(button('Edit outcome',()=>dialog('Edit outcome',id,'outcome','Save outcome',d=>{
        const summary=field(d,'One sentence');summary.value=story.summary;return ()=>({summary:summary.value});
      },true)),button('Retire duplicate',()=>dialog('Retirement preview',id,'retire','Retire story',d=>{
        const dst=field(d,'Redirect to',choices);
        d.append(node('p',story.tasks+' tasks retained. No work moves or counts as Done.'),
          node('p','Open tasks · '+(story.open.join(', ')||'None')),node('p','Incoming links · '+(story.links.join(', ')||'None')),
          node('p',story.request?'Pending '+story.request.gate+' request will close.':'No pending decision.'));
        return ()=>({target:dst.value,target_revision:stories[dst.value]?.revision});
      },true)));
      host.append(actions);
    }
    const evidence=node('details',node('summary','Delivery notes and records'));
    for(const r of story.history.slice().reverse()){
      const operator=r.operator===true;
      const labels={create:'Story created',delivery:'Delivery note',claim:'Review claim',request:'Request',
        outcome:'Outcome edited',pin:'Plan pinned',retire:'Retired',reverse:'Restored',decision:'Decision',revoke:'Revoked'};
      const label=labels[r.kind]||'Entry';
      const title=operator?'Recorded · Operator':label+' (unverified):';
      const item=node('article',node('strong',title));
      item.className=operator?'wf-record wf-operator':'wf-record wf-unverified';
      if(r.kind==='decision' && r.scope!==story.scope)item.append(node('em','for an earlier version'));
      const detail={delivery:r.delivery_notes,claim:r.reviewer+' · '+r.reference,
        request:r.gate+' · '+r.boundaries,decision:r.gate+' · '+r.choice};
      if(detail[r.kind]||operator)item.append(node('p',detail[r.kind]||label));
      item.append(node('small',operator?(r.attribution?'Local browser, identity unverified · ':'Operator · '):'Reported by · ',node('bdi',r.by),' · ',r.at));
      evidence.append(item);
    }
    if(!story.retired && story.can_revoke)
      evidence.append(button('Revoke record',()=>dialog('Revoke recorded decision',id,'revoke','Revoke',()=>()=>({}),true)));
    host.append(evidence,notice);
  }
  if(focus)([...host.querySelectorAll('button')].find(n=>n.textContent===focus)||host).focus({preventScroll:true});
}
