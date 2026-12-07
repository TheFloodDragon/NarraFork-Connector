'use strict';
const test=require('node:test'),assert=require('node:assert/strict');
const {snapshot,size,mount}=require('../downloads.js');
const A='a'.repeat(32),X='1'.repeat(32);
const item={id:X,serverId:A,name:'sample.txt',received:512,total:null,status:'receiving'};
test('unknown length and bytes received are independent of successful commit',()=>{
  assert.equal(snapshot({items:[item]})[0].total,null);
  assert.equal(snapshot({items:[{...item,status:'checking',total:512,canReveal:true}]})[0].canReveal,false);
  assert.equal(snapshot({items:[{...item,status:'completed',total:512,canReveal:true}]})[0].canReveal,true);
  assert.equal(size(1536),'1.5 KiB');
});
test('no paths, ticket URLs, error text or duplicated ids enter the queue view',()=>{
  const [safe]=snapshot({items:[{...item,name:'C:/private/x',reason:'https://host.invalid/?secret=1',path:'forbidden'}]});
  assert.equal(safe.name,'');assert.equal(safe.reason,null);assert.equal('path' in safe,false);
  for(const bad of [[item,item],[{...item,received:-1}],[{...item,status:'savedMaybe'}],[{...item,serverId:null}]])assert.throws(()=>snapshot({items:bad}));
});
test('closing a download view never cancels a transfer or renders a late reply',async()=>{
  let callback,finish,live=true;const ops=[];
  class Element{constructor(tag){this.tag=tag;this.children=[];this.ownerDocument=doc;}setAttribute(){} addEventListener(){} append(...nodes){this.children.push(...nodes);} remove(){this.removed=true;}}
  const doc={hidden:false,createElement:tag=>new Element(tag)},root=new Element('main');
  const pending=mount({root,native:true,servers:[],t:(_,en)=>en,current:()=>live,onDispose:f=>{callback=f;},call:op=>{ops.push(op);return new Promise(r=>{finish=r;});}});
  live=false;callback();finish({items:[item]});await pending;assert.deepEqual(ops,['downloads.list']);assert.ok(root.children[0].removed);
});
