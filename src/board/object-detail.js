// The body of an object: fields, relations, dependencies, comments and files.
import {state} from 'board/state.js';
import {E} from 'board/dom.js';
import {FILE_ICON,svgIcon} from 'board/icons.js';
import {button} from 'board/feedback.js';
import {enableBranchMotion} from 'board/motion.js';
import {personLabel,eventDate,when,fileSize} from 'board/format.js';
import {objectLink} from 'board/links.js';
import {markdownBlock} from 'board/markdown.js';
import {workspaceLinksSection} from 'board/workspace-links.js';
import {incomingGroups} from 'board/link-groups.js';
import {relationGroups,relationTitles} from 'board/relations.js';
export function fillCommonObject(body,detail){
  body.dataset.objectContextAddress=detail.address;
  const r=detail.document,d=r.data;
  const historical=detail.historical??r.revision!==detail.current_revision;
  const heading=body.parentElement?.querySelector(':scope > summary > .node-title,.history-dialog-header h2');
  const full=heading?E('div',undefined,'object-field object-full-title'):null;
  if(full){full.hidden=heading.dataset.truncated!=='true'&&heading.scrollHeight<=heading.clientHeight+1;full.append(E('small','Full title','type-label'),E('p',d.title,'node-description'));}
  if(historical)body.append(E('p','Saved document revision. Current status, comments, files and incoming edges are not shown.','hint'));
  if(r.present===false)body.append(E('p','Historical object. This object is absent from the current tree.','dependency-review'));
  const secondary=E('div',undefined,'object-secondary');
  // The properties come first in the body, right under the row and above the children.
  // A view without the row Properties button, such as the revision dialog, always shows them.
  const fields=E('div',undefined,'object-details'),fieldsToggle=body.parentElement?.querySelector(':scope > summary .fields-button');
  fields.hidden=!!fieldsToggle&&fieldsToggle.getAttribute('aria-expanded')!=='true';body.prepend(fields);
  const meta=E('div',undefined,'object-meta'),at=typeof r.at==='string'&&r.at.trim()?eventDate(r.at):null;
  meta.append(E('span','Revision '+r.revision),...(at?[E('span',at)]:[]),E('span','Owner: '+personLabel(d.owner||'Unassigned')));fields.append(meta);
  if(full)fields.append(full);
  const verification=detail.process?.verification&&({pass:'Passed',fail:'Failed',unverified:'Unverified'}[detail.process.verification]||detail.process.verification);
  if(verification)fields.append(E('p','Verification: '+verification,'node-meta'));
  const remote=historical?null:workspaceLinksSection(detail);
  if(remote)body.append(remote);
  // The text of every object type is body.
  if(typeof d.body==='string'&&d.body.trim())body.append(markdownBlock(d.body,'object-content node-description'));
  // A typed field of the schema shows only when its rule has board: true.
  const typed=state.data.objectTypes?.[detail.kind]?.fields||{};
  for(const [key,value] of Object.entries(d)){
    if(['title','owner','body'].includes(key)||value===null||value===''||(Array.isArray(value)&&value.length===0))continue;
    if(typed[key]&&typed[key].board!==true)continue;
    const field=E('div',undefined,'object-field');
    const refRule=state.data.objectTypes?.[detail.kind]?.references?.[key];
    field.append(E('small',refRule?refRule.title:key.replaceAll('_',' '),'type-label'));
    if(refRule){
      const vals=Array.isArray(value)?value:[value];
      const refs=E('div',undefined,'object-links reference-links');
      for(const v of vals){
        const targetAddress=v.includes(':')?v:refRule.target+':'+v;
        const title=detail.references?.find(l=>l.target===targetAddress)?.title||Object.values(detail.relations||{}).flatMap(r=>r.edges||[]).find(e=>e.to===targetAddress)?.title||v;
        refs.append(objectLink(String(title),targetAddress));
      }
      field.append(refs);
    }else{
      field.append(E('p',typeof value==='string'?value:JSON.stringify(value),'node-description'));
    }
    fields.append(field);
  }
  // The depends_on edges are shown read-only on the board.
  const deps=!historical&&r.present!==false&&body.parentElement?.classList.contains('common-object')?dependencyList(detail):null;
  // A test node shows the deciding result of its test: status, commit and failure message.
  if(detail.result&&!historical){const r=detail.result,group=objectSection('Result','test-result');group.append(E('p',[r.status,r.commit&&'commit '+r.commit.slice(0,7)].filter(Boolean).join(' · '),'test-result-line'));if(r.message)group.append(E('pre',r.message,'test-message'));secondary.append(group);}
  if(deps)secondary.append(deps);
  secondary.append(...relationGroups(detail,objectSection,historical));
  if(!historical)secondary.append(...incomingGroups(detail,objectSection));
  const annotations=historical?{}:detail.annotations||{};
  if(annotations.description){const context=E('div',undefined,'object-field');context.append(E('small','Context','type-label'),E('p',annotations.description,'node-description'));fields.append(context);}
  const comments=Object.values(annotations.comments||{}).filter(comment=>!comment.withdrawn);
  if(comments.length){
    const group=objectSection(comments.length+' '+(comments.length===1?'comment':'comments'),'object-comments');
    for(const comment of comments){const row=E('article',undefined,'note');row.append(E('p',personLabel(comment.actor,comment.alias)+' · '+when(comment.at),'note-meta'),markdownBlock(comment.text,'note-text'));group.append(row);}
    secondary.append(group);
  }
  const files=historical?[]:Array.isArray(detail.files)?detail.files.map(file=>[file.id,file]):Object.entries(annotations.attachments||{}).filter(([,file])=>!file.removed);if(files.length){const group=objectSection('Files '+files.length,'object-files');group.append(attachmentList(files));secondary.append(group);}
  body.append(secondary);
}
export function objectSection(title,cls){
  const group=E('details',undefined,'object-section '+cls);
  group.append(E('summary',title));enableBranchMotion(group);return group;
}
// The depends_on edges of a node, shown read-only on the board with the registry title and pin.
function dependencyList(detail){
  const edges=detail.relations?.depends_on?.edges||[];
  if(!edges.length)return null;
  const box=E('div',undefined,'object-dependencies object-links');
  for(const edge of edges){
    const row=E('p',undefined,'dependency-row'),title=E('span','Depends on','hint');
    relationTitles().then(titles=>{title.textContent=titles.depends_on||'Depends on';});
    row.append(title,objectLink(edge.title||edge.to,edge.to));
    const changed=edge.revision&&edge.current_revision!==edge.revision&&detail.review_required===true;
    const meta=[edge.revision&&'revision '+edge.revision,changed&&'changed'].filter(Boolean);
    if(meta.length)row.append(E('small',meta.join(' · '),'object-link-meta'));
    box.append(row);
  }
  return box;
}
// Кнопка с цифрой. Цифра — это и есть ответ на вопрос «тут что-то обсуждали?»,
// ради которого иначе пришлось бы открывать каждый объект по очереди.
function attachmentList(attachments){
  const list=E('ul',undefined,'files-list');
  for(const [,a] of attachments){
    const li=E('li'),link=E('a',undefined,'file-link');
    link.href='/api/workspaces/'+encodeURIComponent(state.ws)+'/blobs/'+a.hash;
    link.target='_blank';link.rel='noopener';
    const icon=E('span',undefined,'file-icon');icon.append(svgIcon(FILE_ICON,22));
    const info=E('span',undefined,'file-info');
    info.append(E('span',a.name,'file-name'),E('span',[fileSize(a.size),personLabel(a.actor,a.alias),when(a.at)].filter(Boolean).join(' · '),'file-meta'));
    link.append(icon,info,svgIcon('M7 17 17 7 M7 7h10v10',16));
    li.append(link);list.append(li);
  }
  return list;
}
