// The filter drop-downs of the schema filter fields (`filters` of the tree schema). The board
// read gives the present values of each field. A choice is one part of the `data` node
// filter: {"tags":["swap"]} for an element of a list field, {"priority":"p0"} for a string.
// The parts of a link `data` filter that no drop-down shows stay in the filter as they are.
// A date field gets a from and a to date input instead of a drop-down (rangePickers).
import {state} from 'board/state.js';
import {E} from 'board/dom.js';
const DAY=/^\d{4}-\d{2}-\d{2}$/;
// A filter field is a date field when its name ends with _date, or when each present value
// other than "" is a YYYY-MM-DD day.
const dateField=(field,values)=>{const set=values.filter(({value})=>value!=='');return field.endsWith('_date')||(set.length>0&&set.every(({value})=>typeof value==='string'&&DAY.test(value)));};
const filterFields=()=>Array.isArray(state.data.filters)?state.data.filters:[];
// A link filter value as an object, else null. A value that is no JSON object stays as it is.
const linkObject=link=>{try{const parsed=link?JSON.parse(link):null;if(parsed&&typeof parsed==='object'&&!Array.isArray(parsed))return parsed;}catch{}return null;};
export function fieldPickers(picker,link){
  const rest=linkObject(link);
  const selects=[];
  for(const {field,values} of filterFields()){
    if(typeof field!=='string'||!Array.isArray(values)||dateField(field,values))continue;
    const options=values.map(({value,list})=>[JSON.stringify({[field]:list?[value]:value}),value]);
    const select=picker('data.'+field,'Filter '+field,[['','All '+field],...options]);
    select.classList.add('field-filter');select.dataset.field=field;
    // The drop-down takes the part of the link filter for its field.
    const wanted=rest&&field in rest?JSON.stringify({[field]:rest[field]}):null;
    if(wanted&&options.some(([value])=>value===wanted)){select.value=wanted;delete rest[field];}
    selects.push(select);
  }
  return {
    selects,
    // A link value that is no JSON object stays as it is, and the server refuses it.
    parsed:rest!==null||!link,
    rest:()=>rest&&Object.keys(rest).length?JSON.stringify(rest):'',
    data(){
      const merged=Object.assign({},rest||{},...selects.filter(s=>s.value).map(s=>JSON.parse(s.value)));
      return Object.keys(merged).length?JSON.stringify(merged):'';
    },
  };
}
// The from and to date inputs of each date filter field. From is the bound gte and to is the
// bound lte of the `range` node filter, for example {"due_date":{"gte":"2026-12-09"}}. The
// parts of a link `range` filter that no input shows stay in the filter as they are.
export function rangePickers(controls,link){
  const rest=linkObject(link);
  const inputs=[];
  for(const {field,values} of filterFields()){
    if(typeof field!=='string'||!Array.isArray(values)||!dateField(field,values))continue;
    const group=E('span',field,'range-filter');
    for(const [bound,label] of [['gte','from'],['lte','to']]){
      const input=E('input');input.type='date';input.name='range.'+field+'.'+bound;input.title=label;
      input.dataset.field=field;input.dataset.bound=bound;input.setAttribute('aria-label','Filter '+field+' '+label);
      // The input takes the bound of the link filter for its field.
      const own=rest?.[field],value=own&&typeof own==='object'?own[bound]:undefined;
      if(typeof value==='string'&&DAY.test(value)){input.value=value;delete own[bound];if(!Object.keys(own).length)delete rest[field];}
      group.append(input);inputs.push(input);
    }
    controls.append(group);
  }
  return {
    inputs,
    parsed:rest!==null||!link,
    rest:()=>rest&&Object.keys(rest).length?JSON.stringify(rest):'',
    range(){
      const merged=JSON.parse(JSON.stringify(rest||{}));
      for(const input of inputs.filter(i=>i.value)){
        const {field,bound}=input.dataset,own=merged[field];
        merged[field]={...(own&&typeof own==='object'?own:{}),[bound]:input.value};
      }
      return Object.keys(merged).length?JSON.stringify(merged):'';
    },
  };
}
