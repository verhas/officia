/* Choosing an object, two ways: by search, a part of its name or its id
   among the objects the user may read (GET /api/search); or, while nothing
   is typed, by walking the folders like the tree does (GET /api/trees and
   /api/nodes/{id}). Each search result shows its type and the folder it is
   in. Browsing starts in the folder given, else in the one browsed last.

   ObjectPicker.mount(el, {api, types, exclude, need, onPick, onChoose, placeholder, start})
     puts the picker into el; onPick(obj) on a click or the arrow keys,
     onChoose(obj) on a double click or Enter. The object picked stays
     picked until another is: browsing, searching and setTypes do not drop
     it. Returns {focus(), chosen(), setTypes(types)}; setTypes shows only
     those types, searched or browsed.
     start is a folder id to browse first. need is a right, like "relate":
     browsing lists only objects the user has it on (a search does not know).
   ObjectPicker.pick({api, title, hint, types, exclude, need, ok, start})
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
.opk .crumbs{display:flex;flex-wrap:wrap;gap:2px 4px;align-items:center;font-size:13px;color:var(--muted,#667)}
.opk .crumbs button{border:0;background:none;padding:2px 4px;border-radius:5px;font:inherit;color:var(--mag,#c0104f);cursor:pointer}
.opk .crumbs button:hover{background:var(--hover,#f4f5fa)}
.opk .crumbs b{padding:2px 4px;color:var(--ink,#111)}
.opk li.dir{flex-direction:row;align-items:center;gap:6px}
.opk li.dir::before{content:'';width:14px;height:11px;flex:none;border:1.5px solid currentColor;border-radius:2px 2px 3px 3px;opacity:.55}
.opk li.dir::after{content:'›';margin-left:auto;color:var(--muted,#667)}
.opk .bhint{font-size:12px;color:var(--muted,#667);margin:0}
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
  const LAST='officia.pickerFolder';
  function mount(el,o){
    style();
    const ex=new Set(o.exclude||[]);let types=o.types||[];
    el.innerHTML=`<div class="opk"><input type="search" placeholder="${esc(o.placeholder||'Type a part of the name, or an id, or browse the folders below')}" aria-label="Search objects" autocomplete="off"><div class="crumbs" aria-label="Folder"></div><ul role="listbox" aria-label="Objects"></ul><p class="bhint" hidden></p></div>`;
    const q=el.querySelector('input'),ul=el.querySelector('ul'),crumbs=el.querySelector('.crumbs'),bhint=el.querySelector('.bhint');
    // rows: what the list shows, each {obj} to pick or {dir} to open.
    let rows=[],cur=-1,seq=0,timer,at=o.start||localStorage.getItem(LAST)||null,picked=null;
    const paint=()=>{for(const[i,li]of[...ul.querySelectorAll('li[data-i]')].entries())li.setAttribute('aria-selected',String(i===cur));ul.querySelector('[aria-selected=true]')?.scrollIntoView({block:'nearest'})};
    const pickAt=(i,choose)=>{
      cur=i;paint();const r=rows[i];if(!r)return;
      if(r.dir){if(choose)browse(r.dir);return}
      picked=r.obj;o.onPick?.(r.obj);if(choose)o.onChoose?.(r.obj);
    };
    // The object picked is marked again wherever it shows.
    const show=(list,html)=>{rows=list;ul.innerHTML=html;cur=picked?list.findIndex(r=>r.obj?.id===picked.id):-1;paint()};
    const objLi=(x,i,label)=>`<li role="option" data-i="${i}" aria-selected="false"><span>${esc(x.name)}</span><span class="t">${esc(label)}${x.path!==undefined?` · ${x.path?esc(x.path):'in no folder you can see'}`:''}</span></li>`;
    async function search(){
      const my=++seq,text=q.value.trim();
      if(!text)return browse(at);
      crumbs.hidden=true;bhint.hidden=true;
      try{
        const p=new URLSearchParams({q:text,limit:'40'});if(types.length)p.set('types',types.join(','));
        const r=(await o.api('GET','/search?'+p)).filter(x=>!ex.has(x.id));if(my!==seq)return;
        const labels=await Promise.all(r.map(x=>typeTitle(o.api,x.type)));if(my!==seq)return;
        show(r.map(obj=>({obj})),r.map((x,i)=>objLi(x,i,labels[i])).join('')||'<li class="msg">Nothing found.</li>');
      }catch(e){if(my===seq)show([],`<li class="msg">${esc(e.message)}</li>`)}
    }
    /* The folders and objects in a folder, or the trees when id is null. */
    async function browse(id){
      const my=++seq;crumbs.hidden=false;
      try{
        let L=null;
        if(id){try{L=await o.api('GET',`/nodes/${id}`)}catch(e){L=null}}
        if(my!==seq)return;
        if(!L){
          const trees=await o.api('GET','/trees');if(my!==seq)return;
          at=null;localStorage.removeItem(LAST);
          crumbs.innerHTML='<b>All trees</b>';bhint.hidden=true;
          show(trees.map(t=>({dir:t.root_id})),trees.map((t,i)=>`<li class="dir" role="option" data-i="${i}" aria-selected="false">${esc(t.name)}</li>`).join('')||'<li class="msg">There is no tree you may read.</li>');
          return;
        }
        at=L.node.id;localStorage.setItem(LAST,at);
        crumbs.innerHTML=`<button type="button" data-go="">All trees</button>`+L.path.map((c,i)=>' / '+(i===L.path.length-1?`<b>${esc(c.name)}</b>`:c.readable?`<button type="button" data-go="${c.id}">${esc(c.name)}</button>`:'…')).join('');
        const where=L.path.map(c=>c.name).join(' / ');
        const fits=l=>l.object_readable&&!ex.has(l.object_id)&&(!types.length||types.includes(l.object_type))&&(!o.need||l.object_rights.includes(o.need));
        const leaves=L.leaves.filter(fits),other=L.leaves.length-leaves.length;
        const labels=await Promise.all(leaves.map(l=>typeTitle(o.api,l.object_type)));if(my!==seq)return;
        const list=[...L.nodes.map(n=>({dir:n.id,name:n.name})),...leaves.map(l=>({obj:{id:l.object_id,name:l.name,type:l.object_type,path:where}}))];
        show(list,list.map((r,i)=>r.dir?`<li class="dir" role="option" data-i="${i}" aria-selected="false">${esc(r.name)}</li>`:objLi({name:r.obj.name},i,labels[i-L.nodes.length])).join('')||'<li class="msg">This folder is empty.</li>');
        bhint.hidden=!other;bhint.textContent=other?`And ${other} item${other===1?'':'s'} here that cannot be chosen${o.need||types.length?`: ${[types.length&&'of another type',o.need&&`without ${o.need[0].toUpperCase()+o.need.slice(1)} for you`].filter(Boolean).join(', ')}, or this object itself`:''}.`:'';
      }catch(e){if(my===seq)show([],`<li class="msg">${esc(e.message)}</li>`)}
    }
    crumbs.addEventListener('click',e=>{const b=e.target.closest('[data-go]');if(b)browse(b.dataset.go||null)});
    q.addEventListener('input',()=>{clearTimeout(timer);timer=setTimeout(search,180)});
    q.addEventListener('keydown',e=>{
      if(e.key==='ArrowDown'||e.key==='ArrowUp'){e.preventDefault();if(rows.length)pickAt(Math.max(0,Math.min(rows.length-1,cur+(e.key==='ArrowDown'?1:-1))))}
      else if(e.key==='Enter'){e.preventDefault();if(cur<0&&rows.length===1&&rows[0].obj)pickAt(0,true);else if(cur>=0)pickAt(cur,true)}
      else if(e.key==='Backspace'&&!q.value&&at){e.preventDefault();const b=[...crumbs.querySelectorAll('[data-go]')].pop();browse(b?b.dataset.go||null:null)}
    });
    ul.addEventListener('click',e=>{const li=e.target.closest('li[data-i]');if(!li)return;const i=+li.dataset.i;pickAt(i,!!rows[i]?.dir)});
    ul.addEventListener('dblclick',e=>{const li=e.target.closest('li[data-i]');if(li&&rows[+li.dataset.i]?.obj)pickAt(+li.dataset.i,true)});
    search();
    return{focus:()=>q.focus(),chosen:()=>picked,
      setTypes:t=>{types=t||[];search()}};
  }
  function pick(o){
    style();
    return new Promise(done=>{
      const d=document.createElement('dialog');d.className='opkd';
      d.innerHTML=`<h2>${esc(o.title||'Choose an object')}</h2>${o.hint?`<p class="hint">${esc(o.hint)}</p>`:''}<div class="opkm"></div><p class="hint opkc"></p><div class="acts"><button type="button" class="btn" data-x="cancel">Cancel</button><button type="button" class="btn pri" data-x="ok" disabled>${esc(o.ok||'Choose')}</button></div>`;
      document.body.append(d);
      const ok=d.querySelector('[data-x=ok]');
      const finish=v=>{d.close();d.remove();done(v)};
      const p=mount(d.querySelector('.opkm'),{...o,onPick:x=>{ok.disabled=!x;d.querySelector('.opkc').innerHTML=x?`Chosen: <b>${esc(x.name)}</b>${x.path?' in '+esc(x.path):''}`:''},onChoose:x=>finish(x)});
      d.addEventListener('cancel',e=>{e.preventDefault();finish(undefined)});
      d.addEventListener('click',e=>{const b=e.target.closest('[data-x]');if(!b)return;if(b.dataset.x==='cancel')finish(undefined);else{const x=p.chosen();if(x)finish(x)}});
      d.showModal();p.focus();
    });
  }
  window.ObjectPicker={mount,pick};
})();
