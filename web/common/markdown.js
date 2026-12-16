/* Markdown to HTML, for notes. Everything is escaped first, so HTML in a note
   shows as text, and links and images lead only to web and mail addresses.
   Supports headings, paragraphs, emphasis, strikethrough, code, fenced code,
   quotes, nested and task lists, tables, rules, links and images. */
(function(root){
const esc=s=>s.replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const safe=(u,img)=>(img?/^https?:\/\//i:/^(https?:\/\/|mailto:|\/(?!\/)|#)/i).test(u);
function inline(src){
  const kept=[],keep=h=>'\u0001'+(kept.push(h)-1)+'\u0002';
  let s=src.replace(/[\u0001\u0002]/g,'');
  s=s.replace(/(`+)([\s\S]*?[^`])\1(?!`)/g,(m,t,c)=>keep('<code>'+esc(c.replace(/^ (.*) $/,'$1'))+'</code>'));
  s=s.replace(/\\([\\`*_{}\[\]()#+\-.!|~>])/g,(m,c)=>keep(esc(c)));
  const link=u=>`<a href="${esc(u)}" target="_blank" rel="noopener noreferrer">`;
  s=s.replace(/!\[([^\]]*)\]\(\s*([^\s)]+)(?:\s+"([^"]*)")?\s*\)/g,(m,a,u)=>safe(u,true)?keep(`<img src="${esc(u)}" alt="${esc(a)}" loading="lazy">`):a);
  s=s.replace(/\[([^\]]+)\]\(\s*([^\s)]+)(?:\s+"([^"]*)")?\s*\)/g,(m,t,u)=>safe(u)?keep(link(u))+t+keep('</a>'):t);
  s=s.replace(/<(https?:\/\/[^\s<>]+)>/g,(m,u)=>keep(link(u)+esc(u)+'</a>'));
  s=s.replace(/(^|[\s(])(https?:\/\/[^\s<>\u0001]*[^\s<>\u0001.,;:!?)'"*_])/g,(m,p,u)=>p+keep(link(u)+esc(u)+'</a>'));
  s=esc(s);
  s=s.replace(/\*\*(?=\S)([\s\S]*?\S)\*\*/g,'<strong>$1</strong>').replace(/(^|[^\w])__(?=\S)([\s\S]*?\S)__(?!\w)/g,'$1<strong>$2</strong>')
   .replace(/\*(?=[^\s*])([^*]*[^\s*])\*/g,'<em>$1</em>').replace(/(^|[^\w])_(?=[^\s_])([^_]*[^\s_])_(?!\w)/g,'$1<em>$2</em>')
   .replace(/~~(?=\S)([\s\S]*?\S)~~/g,'<del>$1</del>').replace(/(?: {2,}|\\)\n/g,'<br>\n');
  // Kept parts may hold others (a code span in a link's text).
  for(let i=0;i<5&&s.includes('\u0001');i++)s=s.replace(/\u0001(\d+)\u0002/g,(m,n)=>kept[n]);
  return s;
}
const ITEM=/^( {0,3})([-*+]|\d{1,9}[.)])( +|$)/,RULE=/^ {0,3}([-*_])( *\1){2,} *$/,FENCE=/^ {0,3}(`{3,}|~{3,})\s*([\w+-]*)[^`]*$/,HEAD=/^ {0,3}(#{1,6})(?:\s+(.*?))?(?:\s+#+)?\s*$/;
const cells=l=>l.trim().replace(/^\||\|$/g,'').split(/(?<!\\)\|/).map(c=>c.trim());
const SEP=/^ {0,3}\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/;
function blocks(lines,depth){
  const out=[];let i=0,tight=true;
  if(depth>20)return{html:esc(lines.join('\n')),tight};
  while(i<lines.length){
    const l=lines[i];let m;
    if(!l.trim()){i++;if(out.length&&i<lines.length)tight=false;continue}
    if((m=FENCE.exec(l))){
      const end=new RegExp('^ {0,3}'+m[1][0]+'{'+m[1].length+',}\\s*$'),c=[];i++;
      while(i<lines.length&&!end.test(lines[i]))c.push(lines[i++]);
      i++;out.push(`<pre><code>${esc(c.join('\n'))}</code></pre>`);continue;
    }
    if((m=HEAD.exec(l))){const n=m[1].length;out.push(`<h${n}>${inline(m[2]||'')}</h${n}>`);i++;continue}
    if(RULE.test(l)){out.push('<hr>');i++;continue}
    if(/^ {0,3}>/.test(l)){const q=[];while(i<lines.length&&lines[i].trim()&&(/^ {0,3}>/.test(lines[i])||q.length))q.push(lines[i++].replace(/^ {0,3}> ?/,''));out.push(`<blockquote>${blocks(q,depth+1).html}</blockquote>`);continue}
    if((m=ITEM.exec(l))){
      const kind=t=>/\d/.test(t)?t.slice(-1):t,first=kind(m[2]),num=parseInt(m[2],10),items=[];let loose=false;
      while(i<lines.length&&(m=ITEM.exec(lines[i]))&&kind(m[2])===first&&!RULE.test(lines[i])){
        const w=m[1].length+m[2].length+Math.min(m[3].length||1,4),it=[lines[i].slice(m[0].length)];i++;
        while(i<lines.length){
          if(!lines[i].trim()){let k=i;while(k<lines.length&&!lines[k].trim())k++;if(k<lines.length&&/^ */.exec(lines[k])[0].length>=w){while(i<k){it.push('');i++}continue}if(k<lines.length&&ITEM.test(lines[k])&&kind(ITEM.exec(lines[k])[2])===first){loose=true;i=k}break}
          const ind=/^ */.exec(lines[i])[0].length;
          if(ind>=w)it.push(lines[i++].slice(w));
          else if(ITEM.test(lines[i])||FENCE.test(lines[i])||HEAD.test(lines[i])||RULE.test(lines[i])||/^ {0,3}>/.test(lines[i]))break;
          else it.push(lines[i++].trim());
        }
        items.push(it);
      }
      const body=items.map(it=>{
        const t=/^\[([ xX])\]\s+/.exec(it[0]);if(t)it[0]=it[0].slice(t[0].length);
        const b=blocks(it,depth+1);if(!b.tight)loose=true;return{t,b};
      }).map(({t,b})=>`<li${t?' class="task"':''}>${t?`<input type="checkbox" disabled${t[1]!==' '?' checked':''}> `:''}${loose?b.html:b.html.replace(/^<p>([\s\S]*?)<\/p>/,'$1')}</li>`).join('\n');
      out.push(/\d/.test(String(num))?`<ol${num!==1?` start="${num}"`:''}>${body}</ol>`:`<ul>${body}</ul>`);continue;
    }
    if(l.includes('|')&&i+1<lines.length&&SEP.test(lines[i+1])&&cells(l).length===cells(lines[i+1]).length){
      const h=cells(l),al=cells(lines[i+1]).map(c=>/^:-*:$/.test(c)?'center':/:$/.test(c)?'right':/^:/.test(c)?'left':''),td=(g,c,k)=>`<${g}${al[k]?` style="text-align:${al[k]}"`:''}>${inline((c||'').replace(/\\\|/g,'|'))}</${g}>`;
      i+=2;const r=[];while(i<lines.length&&lines[i].includes('|')&&lines[i].trim())r.push(cells(lines[i++]));
      out.push(`<table><thead><tr>${h.map((c,k)=>td('th',c,k)).join('')}</tr></thead><tbody>${r.map(x=>`<tr>${h.map((_,k)=>td('td',x[k],k)).join('')}</tr>`).join('')}</tbody></table>`);continue;
    }
    if(/^ {4}/.test(l)){const c=[];while(i<lines.length&&(/^ {4}/.test(lines[i])||!lines[i].trim()))c.push(lines[i++].slice(4));while(c.length&&!c.at(-1).trim())c.pop();out.push(`<pre><code>${esc(c.join('\n'))}</code></pre>`);continue}
    const p=[];let under=0;
    while(i<lines.length&&lines[i].trim()){
      if(p.length){const u=/^ {0,3}(=+|-+)\s*$/.exec(lines[i]);if(u){under=u[1][0]==='='?1:2;i++;break}
        const o=ITEM.exec(lines[i]);if(HEAD.test(lines[i])||FENCE.test(lines[i])||RULE.test(lines[i])||/^ {0,3}>/.test(lines[i])||(o&&o[3]))break}
      p.push(lines[i++].replace(/^ +/,''));
    }
    const h=inline(p.join('\n').trimEnd());out.push(under?`<h${under}>${h}</h${under}>`:`<p>${h}</p>`);
  }
  return{html:out.join('\n'),tight};
}
root.markdown=src=>blocks(String(src??'').replace(/\r\n?/g,'\n').replace(/\t/g,'    ').split('\n'),0).html;
})(globalThis);
