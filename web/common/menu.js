/* Right-click menus.

   window.officiaMenu.open(x, y, entries) shows a menu of entries: objects
   {label, key, disabled, title, run}, or '-' for a separator.

   Anywhere else on a page, right-clicking offers the buttons of the nearest
   thing that has some: an inbox entry, a row of a table, the details panel, a
   dialog's buttons, the top bar. Each entry clicks its button, so it does
   exactly what the button does and is enabled exactly when the button is.
   Where the nearest such thing holds several rows with buttons of their own,
   the choice would be unclear, and the browser's menu stays; so it does for
   more than ten buttons, a palette or a list rather than actions. So it does in
   fields, editors, links and selected text. Shift+F10 and the menu key open
   the menu for what has the focus. A page handles a place itself by calling
   preventDefault on the contextmenu event before it reaches the document. */
(()=>{
  const css=`.omenu{position:fixed;z-index:1000;min-width:190px;max-width:340px;max-height:calc(100vh - 8px);overflow:auto;padding:5px;background:var(--panel,Canvas);color:var(--ink,CanvasText);border:1px solid var(--line,#ccc);border-radius:9px;box-shadow:0 8px 28px rgba(0,0,0,.25);display:flex;flex-direction:column;font:inherit;font-size:14px;margin:0}
.omenu button{all:unset;box-sizing:border-box;padding:7px 12px;border-radius:6px;cursor:pointer;display:flex;justify-content:space-between;gap:18px;white-space:nowrap}
.omenu button:hover:not(:disabled),.omenu button:focus-visible{background:var(--hover,rgba(127,127,127,.15));outline:none}
.omenu button:disabled{color:var(--muted,GrayText);cursor:default}
.omenu .k{color:var(--muted,GrayText);font-size:12px}
.omenu hr{border:0;border-top:1px solid var(--line,#ccc);margin:4px 2px}`;
  const st=document.createElement('style');st.textContent=css;document.head.append(st);
  const esc=s=>String(s??'').replace(/[&<>"]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'})[c]);
  let cur=null,from=null;

  function close(){if(!cur)return;cur.remove();cur=null;if(from?.isConnected)from.focus({preventScroll:true});from=null}
  function open(x,y,entries){
    close();
    const list=entries.filter((e,i,a)=>e!=='-'||(i>0&&i<a.length-1&&a[i-1]!=='-'));
    if(!list.some(e=>e!=='-'))return false;
    const m=document.createElement('div');m.className='omenu';m.setAttribute('role','menu');
    m.innerHTML=list.map((e,i)=>e==='-'?'<hr>':`<button type="button" role="menuitem" data-i="${i}"${e.disabled?' disabled':''}${e.title?` title="${esc(e.title)}"`:''}>${esc(e.label)}${e.key?`<span class="k">${esc(e.key)}</span>`:''}</button>`).join('');
    // A modal dialog is in the top layer: the menu goes inside it to show.
    const host=[...document.querySelectorAll('dialog[open]')].pop()||document.body;
    host.append(m);cur=m;from=document.activeElement;
    const r=m.getBoundingClientRect();
    m.style.left=Math.max(4,Math.min(x,innerWidth-r.width-4))+'px';
    m.style.top=Math.max(4,Math.min(y,innerHeight-r.height-4))+'px';
    (m.querySelector('button:not(:disabled)')||m).focus({preventScroll:true});
    m.addEventListener('click',e=>{const b=e.target.closest('button[data-i]');if(!b||b.disabled)return;const it=list[+b.dataset.i];close();it.run()});
    m.addEventListener('keydown',e=>{
      e.stopPropagation();
      const bs=[...m.querySelectorAll('button:not(:disabled)')],i=bs.indexOf(document.activeElement),n=bs.length;
      if(e.key==='Escape'||e.key==='Tab'){e.preventDefault();close()}
      else if((e.key==='ArrowDown'||e.key==='ArrowUp')&&n){e.preventDefault();bs[(i+(e.key==='ArrowDown'?1:-1)+n)%n].focus()}
      else if(e.key==='Home'||e.key==='End'){e.preventDefault();bs[e.key==='Home'?0:n-1]?.focus()}
    });
    return true;
  }

  const BTN='button,label.btn,a.btn';
  const shown=b=>!b.closest('.omenu')&&!b.hidden&&b.getClientRects().length>0&&getComputedStyle(b).visibility!=='hidden';
  const label=b=>{
    const t=(b.matches('label')?[...b.childNodes].filter(n=>n.nodeType===3).map(n=>n.textContent).join(''):b.textContent).replace(/\s+/g,' ').trim();
    const own=b.getAttribute('aria-label')||(/[\p{L}\p{N}]/u.test(t)?t:(b.title||t));
    // A button next to a value says what it acts on through the value's term:
    // "Access: Change…".
    const dd=b.closest('dd'),dt=dd?.previousElementSibling;
    return dt?.matches('dt')&&!b.getAttribute('aria-label')?`${dt.textContent.trim()}: ${own}`:own;
  };
  // The buttons that go with a place: of the nearest element that has some,
  // unless that element is a list of rows with buttons of their own.
  function buttonsFor(el){
    for(let p=el;p&&p!==document.documentElement;p=p.parentElement){
      const bs=[...p.querySelectorAll(BTN)].filter(shown);
      if(!bs.length)continue;
      // A button in a row of p's that is not the row clicked belongs to
      // another entry: which one was meant is unclear.
      if(bs.some(b=>{const r=b.closest('li,tr');return r&&r!==p&&p.contains(r)&&!r.contains(el)}))return null;
      // A palette or a list of things to pick is no menu.
      if(bs.length>10)return null;
      return bs;
    }
    return null;
  }
  function entriesFor(bs){
    const out=[];let last=null;
    for(const b of bs){
      // A new group of buttons starts after a separator.
      const g=b.closest('.bar,.acts,.dacts,li,tr,header,form,section,div');
      if(last&&g!==last&&out.length)out.push('-');last=g;
      out.push({label:label(b),disabled:b.disabled||b.getAttribute('aria-disabled')==='true',title:b.disabled?b.title:'',run:()=>b.click()});
    }
    return out;
  }
  const skip=t=>t.closest('input,textarea,select,[contenteditable],[contenteditable=""],.cm-editor,a[href],.omenu')||String(getSelection?.()||'').trim();
  document.addEventListener('contextmenu',e=>{
    if(e.defaultPrevented||e.shiftKey||skip(e.target))return;
    const bs=buttonsFor(e.target);if(!bs)return;
    if(open(e.clientX,e.clientY,entriesFor(bs)))e.preventDefault();
  });
  document.addEventListener('keydown',e=>{
    if(cur||e.defaultPrevented||(e.key!=='ContextMenu'&&!(e.key==='F10'&&e.shiftKey)))return;
    const t=document.activeElement||document.body;if(t!==document.body&&skip(t))return;
    const bs=buttonsFor(t);if(!bs)return;
    const r=t.getBoundingClientRect();
    if(open(r.left+16,Math.min(r.bottom,innerHeight/2),entriesFor(bs)))e.preventDefault();
  });
  document.addEventListener('mousedown',e=>{if(cur&&!e.target.closest('.omenu'))close()},true);
  addEventListener('resize',close);addEventListener('blur',close);
  document.addEventListener('scroll',e=>{if(cur&&!cur.contains(e.target))close()},true);
  window.officiaMenu={open,close,isOpen:()=>!!cur};
})();
