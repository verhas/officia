/* Login: a request the server refuses with 401 means the session has ended
   (or never began), so the page goes to the login page, which comes back
   here afterwards. Logging in and out themselves are left alone. */
(()=>{
  const plain=window.fetch.bind(window);
  const own=u=>{try{const p=new URL(String(u instanceof Request?u.url:u),location.href);return p.origin===location.origin&&p.pathname.startsWith('/api/')&&!/^\/api\/(login|logout|session)\b/.test(p.pathname)}catch(e){return false}};
  window.fetch=async(...args)=>{
    const r=await plain(...args);
    if(r.status===401&&own(args[0])&&!location.pathname.startsWith('/login/'))
      location.assign('/login/?next='+encodeURIComponent(location.pathname+location.search+location.hash));
    return r;
  };
  // Personal settings the pages apply: the colours at once from the last
  // known value, then as the server says. officiaUi resolves to them all.
  const theme=t=>{const e=document.documentElement;e.style.colorScheme=t==='light'||t==='dark'?t:'';e.dataset.theme=t||'auto'};
  theme(localStorage.getItem('officia.theme'));
  window.officiaApplyTheme=theme;
  window.officiaLoadUi=()=>{
    const h={},u=localStorage.getItem('officia.user');if(u)h['x-officia-user']=u;
    return plain('/api/settings/ui',{headers:h}).then(r=>r.ok?r.json():{}).then(v=>{if(v.theme){localStorage.setItem('officia.theme',v.theme);theme(v.theme)}return v}).catch(()=>({}));
  };
  window.officiaUi=location.pathname.startsWith('/login/')?Promise.resolve({}):window.officiaLoadUi();
  window.officiaLogout=async()=>{
    await plain('/api/logout',{method:'POST'}).catch(()=>{});
    localStorage.removeItem('officia.user');localStorage.removeItem('officia.god');
    location.assign('/login/');
  };
})();
