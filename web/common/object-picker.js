/* Choosing an object: a search box and what it finds, by name or id, among
   the objects the user may read (GET /api/search). Each result shows its
   type and the folder it is in.

   ObjectPicker.mount(el, {api, types, exclude, onPick, onChoose, placeholder})
     puts the picker into el; onPick(obj) on a click or the arrow keys,
     onChoose(obj) on a double click or Enter. Returns {focus(), chosen(),
     setTypes(types)}; setTypes searches again among those types. The list
     shows only once there is something typed.
   ObjectPicker.pick({api, title, hint, types, exclude, ok})
     a dialog of its own; resolves to the object, or undefined.

   api(method, path) is the page's own API call, so that acting as another
   user and god mode go along. An object is {id, name, type, path}. */
(()=>{
  const esc=s=>String(s??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  const css=`.opk{display:flex;flex-direction:column;gap:8px;min-width:0}
.opk input[type=search]{width:100%;box-sizing:border-box;font:inherit;padding:8px 10px;border:1px solid var(--line,#ccd);border-radius:7px;background:var(--panel,#fff);color:inherit}
.opk ul[hidden]{display:none}
.opk ul{list-style:none;margin:0;padding:0;max-height:260px;overflow:auto;border:1px solid var(--line,#ccd);border-radius:7px}
.opk li{padding:6px 10px;cursor:pointer;border-bottom:1px solid var(--line,#eee);display:flex;flex-direction:column;gap:1px}
.opk li:last-child{border-bottom:0}
.opk li:hover{background:var(--hover,#f4f5fa)}
.opk li[aria-selected=true]{background:var(--magsoft,#fde7ef);color:var(--mag,#c0104f)}
.opk li .t{font-size:12px;color:var(--muted,#667)}
.opk li.msg{cursor:default;color:var(--muted,#667);background:none}
dialog.opkd{border:0;border-radius:12px;padding:18px;width:min(560px,calc(100vw - 32px));background:var(--panel,#fff);color:var(--ink,#111);box-shadow:0 10px 40px rgba(0,0,0,.3)}
dialog.opkd::backdrop{background:rgba(10,20,50,.45)}
dialog.opkd h2{margin:0 0 6px;font-size:18px}
dialog.opkd .acts{display:flex;justify-content:flex-end;gap:8px;margin-top:12px}
dialog.opkd .btn{border:1px solid var(--line,#ccd);background:var(--panel,#fff);color:inherit;border-radius:7px;padding:6px 12px;min-height:34px;cursor:pointer;font:inherit}
dialog.opkd .btn.pri{background:var(--mag,#c0104f);border-color:var(--mag,#c0104f);color:#fff}
dialog.opkd .btn:disabled{opacity:.5;cursor:default}
dialog.opkd .hint{color:var(--muted,#667);font-size:13px;margin:0 0 8px}`;
  function style(){if(document.getElementById('opkcss'))return;const s=document.createElement('style');s.id='opkcss';s.textContent=css;document.head.append(s)}
  let titles=null;
  async function typeTitle(api,t){
    if(!titles){titles=new Map();try{for(const x of await api('GET','/types'))titles.set(x.name,x.title)}catch(e){}}
    return titles.get(t)||t;
  }
  function mount(el,o){
    style();
    const ex=new Set(o.exclude||[]);let types=o.types||[];
    el.innerHTML=`<div class="opk"><input type="search" placeholder="${esc(o.placeholder||'Type a part of the name, or an id')}" aria-label="Search objects" autocomplete="off"><ul role="listbox" aria-label="Objects found" hidden></ul></div>`;
    const q=el.querySelector('input'),ul=el.querySelector('ul');
    let found=[],cur=-1,seq=0,timer;
    const paint=()=>{for(const[i,li]of[...ul.querySelectorAll('li[data-i]')].entries())li.setAttribute('aria-selected',String(i===cur));ul.querySelector('[aria-selected=true]')?.scrollIntoView({block:'nearest'})};
    const pickAt=(i,choose)=>{cur=i;paint();const x=found[i];if(!x)return;o.onPick?.(x);if(choose)o.onChoose?.(x)};
    async function search(){
      const my=++seq,text=q.value.trim();
      ul.hidden=!text;
      if(!text){found=[];cur=-1;ul.innerHTML='';o.onPick?.(null);return}
      try{
        const p=new URLSearchParams({q:text,limit:'40'});if(types.length)p.set('types',types.join(','));
        const r=(await o.api('GET','/search?'+p)).filter(x=>!ex.has(x.id));if(my!==seq)return;
        const labels=await Promise.all(r.map(x=>typeTitle(o.api,x.type)));
        found=r;cur=-1;o.onPick?.(null);
        ul.innerHTML=r.map((x,i)=>`<li role="option" data-i="${i}" aria-selected="false"><span>${esc(x.name)}</span><span class="t">${esc(labels[i])} · ${x.path?esc(x.path):'in no folder you can see'}</span></li>`).join('')||'<li class="msg">Nothing found.</li>';
      }catch(e){if(my===seq)ul.innerHTML=`<li class="msg">${esc(e.message)}</li>`}
    }
    q.addEventListener('input',()=>{clearTimeout(timer);timer=setTimeout(search,180)});
    q.addEventListener('keydown',e=>{
      if(e.key==='ArrowDown'||e.key==='ArrowUp'){e.preventDefault();if(found.length)pickAt(Math.max(0,Math.min(found.length-1,cur+(e.key==='ArrowDown'?1:-1))))}
      else if(e.key==='Enter'){e.preventDefault();if(cur<0&&found.length===1)pickAt(0,true);else if(cur>=0)pickAt(cur,true)}
    });
    ul.addEventListener('click',e=>{const li=e.target.closest('li[data-i]');if(li)pickAt(+li.dataset.i)});
    ul.addEventListener('dblclick',e=>{const li=e.target.closest('li[data-i]');if(li)pickAt(+li.dataset.i,true)});
    return{focus:()=>q.focus(),chosen:()=>found[cur]||null,
      setTypes:t=>{types=t||[];if(q.value.trim())search()}};
  }
  function pick(o){
    style();
    return new Promise(done=>{
      const d=document.createElement('dialog');d.className='opkd';
      d.innerHTML=`<h2>${esc(o.title||'Choose an object')}</h2>${o.hint?`<p class="hint">${esc(o.hint)}</p>`:''}<div class="opkm"></div><div class="acts"><button type="button" class="btn" data-x="cancel">Cancel</button><button type="button" class="btn pri" data-x="ok" disabled>${esc(o.ok||'Choose')}</button></div>`;
      document.body.append(d);
      const ok=d.querySelector('[data-x=ok]');
      const finish=v=>{d.close();d.remove();done(v)};
      const p=mount(d.querySelector('.opkm'),{...o,onPick:x=>{ok.disabled=!x},onChoose:x=>finish(x)});
      d.addEventListener('cancel',e=>{e.preventDefault();finish(undefined)});
      d.addEventListener('click',e=>{const b=e.target.closest('[data-x]');if(!b)return;if(b.dataset.x==='cancel')finish(undefined);else{const x=p.chosen();if(x)finish(x)}});
      d.showModal();p.focus();
    });
  }
  window.ObjectPicker={mount,pick};
})();
