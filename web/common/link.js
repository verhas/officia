/* What the linked directory could not take. After a change the server says
   so in the x-officia-link header, as percent-encoded JSON: a list of
   sentences. Shown at the bottom of the page until closed. */
(()=>{
  const plain=window.fetch.bind(window);
  window.fetch=async(...args)=>{
    const r=await plain(...args),h=r.headers.get('x-officia-link');
    if(h){try{show(JSON.parse(decodeURIComponent(h)))}catch(e){}}
    return r;
  };
  const esc=s=>String(s).replace(/[&<>"]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
  function show(list){
    if(!list.length)return;
    let b=document.getElementById('linknote');
    if(!b){
      b=document.createElement('div');b.id='linknote';b.setAttribute('role','alert');
      b.style.cssText='position:fixed;left:16px;bottom:16px;max-width:min(560px,calc(100vw - 32px));z-index:1000;background:#fff4d6;border:1px solid #e8c45a;color:#5a4300;border-radius:8px;padding:10px 36px 10px 12px;font:14px/1.4 system-ui,sans-serif;box-shadow:0 4px 16px rgba(0,0,0,.15)';
      document.body.append(b);
    }
    b.innerHTML=`<b>Not written to the linked directory</b><ul style="margin:6px 0 0;padding-left:18px">${list.map(m=>`<li>${esc(m)}</li>`).join('')}</ul><button type="button" aria-label="Close" style="position:absolute;top:6px;right:8px;border:0;background:none;font-size:18px;cursor:pointer;color:inherit">×</button>`;
    b.querySelector('button').onclick=()=>b.remove();
    window.dispatchEvent(new CustomEvent('officia-link',{detail:list}));
  }
})();
