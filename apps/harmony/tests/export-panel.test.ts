import { describe, expect, test } from 'bun:test';
import type { ExportMethods, Server } from '../entry/src/main/ets/host/Connector';

const row:Server={id:'a'.repeat(32),profile:'b'.repeat(32),authEpoch:3,userId:'subject',selected:true,cleanup:null,name:'fixture',url:'http://fixture.invalid/n/'};
function methods(source:string,names:string[]):string {
  return names.map(name=>{
    const match=new RegExp(`^  (?:private )?(?:async )?${name}\\(`,'m').exec(source);if(!match)throw Error('missing method '+name);
    const start=match.index,open=source.indexOf('{',start);let end=open+1,depth=1;
    while(depth&&end<source.length){if(source[end]==='{')depth++;else if(source[end]==='}')depth--;end++;}
    if(depth)throw Error('unclosed method');return source.slice(start,end);
  }).join('\n');
}
async function fixture(){
  const source=await Bun.file(new URL('../entry/src/main/ets/pages/ExportPanel.ets',import.meta.url)).text();
  const code=new Bun.Transpiler({loader:'ts'}).transformSync(`class Model {${methods(source,['wipe','reset','active','matches','loadMethods','canExport','start'])}}`);
  let capabilities:ExportMethods={totp:true,backupCode:true,passkey:false},calls=0,methodCalls=0;
  const copies:Uint8Array[]=[],borrowed:Uint8Array[]=[],startArguments:number[][]=[];
  let finish:()=>Promise<string>=async()=> 'dj-1';
  const core={list:async()=>[row],exportMethods:async()=>{methodCalls++;return capabilities;},
    exportDownload:async(_row:Server,selection:number,method:number,password:Uint8Array,code:Uint8Array,phrase:Uint8Array,fd:number,limit:number,current:()=>boolean)=>{
      if(!current())throw Error('stale');calls++;startArguments.push([selection,method,fd,limit]);
      copies.push(password.slice(),code.slice(),phrase.slice());borrowed.push(password,code,phrase);
      return finish();}};
  const panel=new Function('host','util','downloads','AppStorage',`${code}\nreturn new Model();`)(
    {core},{TextEncoder:class{encodeInto(value:string){return new TextEncoder().encode(value);}}},
    {startPrepared:async(_row:Server,start:(fd:number,limit:number,live:()=>boolean)=>Promise<string>,name:string)=>{
      expect(name).toBe('narrafork-export.zip');return start(7,1024*1024*1024,()=>true);}}, {get:()=>true});
  Object.assign(panel,{serverId:row.id,profile:row.profile,authEpoch:3,mount:row.url,selected:true,reveal:true,attached:true,generation:1,
    requests:true,sessions:true,providers:false,backup:false,password:'',code:'',passphrase:'',confirmation:'',methods:null,busy:false,message:'',inputs:[],t:(zh:string)=>zh});
  return{panel,source,copies,borrowed,startArguments,calls:()=>calls,methodCalls:()=>methodCalls,
    capabilities:(value:ExportMethods)=>{capabilities=value;},finish:(value:()=>Promise<string>)=>{finish=value;}};
}

describe('Harmony native ExportPanel algorithms, extracted without claiming ArkUI SDK compilation',()=>{
  test('ordinary export needs an explicit click and passes only selected flags with three empty inputs',async()=>{
    const x=await fixture();expect(x.calls()).toBe(0);expect(x.panel.canExport()).toBe(true);
    await x.panel.start();expect(x.calls()).toBe(1);expect(x.startArguments).toEqual([[3,0,7,1024*1024*1024]]);
    expect(x.copies.map(value=>value.byteLength)).toEqual([0,0,0]);expect(x.panel.message).toContain('下载列表');
  });
  test('provider export refuses missing second factor and passkey-only state instead of silently downgrading',async()=>{
    const x=await fixture();x.panel.providers=true;x.capabilities({totp:false,backupCode:false,passkey:true});
    await x.panel.loadMethods();expect(x.methodCalls()).toBe(1);expect(x.panel.message).toContain('不会降级');
    Object.assign(x.panel,{password:'password',code:'123456',passphrase:'long-passphrase',confirmation:'long-passphrase'});
    expect(x.panel.canExport()).toBe(false);await x.panel.start();expect(x.calls()).toBe(0);
  });
  test('TOTP provider export validates both secrets and matching sealing phrase, then clears UI and typed bytes',async()=>{
    const x=await fixture();x.panel.providers=true;await x.panel.loadMethods();
    Object.assign(x.panel,{password:'password',code:'123456',passphrase:'long-passphrase',confirmation:'different-phrase'});
    expect(x.panel.canExport()).toBe(false);x.panel.confirmation='long-passphrase';expect(x.panel.canExport()).toBe(true);
    await x.panel.start();expect(x.startArguments[0]).toEqual([7,1,7,1024*1024*1024]);
    expect(x.copies.map(value=>new TextDecoder().decode(value))).toEqual(['password','123456','long-passphrase']);
    expect(x.borrowed.every(value=>value.every(byte=>byte===0))).toBe(true);
    expect([x.panel.password,x.panel.code,x.panel.passphrase,x.panel.confirmation]).toEqual(['','','','']);
  });
  test('backup-only accounts choose backup explicitly; invalid TOTP/backup characters and size limits cannot dispatch',async()=>{
    const x=await fixture();x.panel.providers=true;x.capabilities({totp:false,backupCode:true,passkey:false});await x.panel.loadMethods();
    expect(x.panel.backup).toBe(true);
    Object.assign(x.panel,{password:'password',code:'ABCD-1234',passphrase:'long-passphrase',confirmation:'long-passphrase'});expect(x.panel.canExport()).toBe(true);
    x.panel.code='invalid space';expect(x.panel.canExport()).toBe(false);x.panel.code='ABCD-1234';
    x.panel.password='p'.repeat(201);expect(x.panel.canExport()).toBe(false);x.panel.password='password';
    x.panel.passphrase='x'.repeat(9);x.panel.confirmation=x.panel.passphrase;expect(x.panel.canExport()).toBe(false);
  });
  test('hiding the panel while native preparation is pending wipes all held inputs and ignores late success',async()=>{
    const x=await fixture();x.panel.providers=true;await x.panel.loadMethods();
    Object.assign(x.panel,{password:'password',code:'123456',passphrase:'long-passphrase',confirmation:'long-passphrase'});
    let entered=()=>{},resolve!:(value:string)=>void;const hold=new Promise<string>(r=>{resolve=r;}),invoked=new Promise<void>(r=>{entered=r;});
    x.finish(()=>{entered();return hold;});const pending=x.panel.start();await invoked;
    x.panel.reveal=false;x.panel.reset();expect(x.borrowed.every(value=>value.every(byte=>byte===0))).toBe(true);
    resolve('dj-1');await pending;expect(x.panel.message).toBe('');expect(x.panel.busy).toBe(false);expect(x.panel.methods).toBeNull();
  });
  test('a changed profile or mount cannot submit a previously enabled export form',async()=>{
    const x=await fixture();x.panel.mount='http://fixture.invalid/other/';await x.panel.start();expect(x.calls()).toBe(0);expect(x.panel.message).toContain('未能开始');
  });
  test('native UI keeps HTTP disclosure and password/code/passphrase controls non-autofilling and noncopyable',async()=>{
    const x=await fixture();expect(x.source).toContain('showHttpWarning(this.mount,this.warnHttp)');expect(x.source).toContain('HTTP 明文连接');
    expect((x.source.match(/enableAutoFill\(false\)/g)||[]).length).toBe(4);expect((x.source.match(/copyOption\(CopyOptions.None\)/g)||[]).length).toBe(4);
    expect(x.source).not.toContain('JSON.stringify');expect(x.source).toContain('DownloadPanel({serverId:this.serverId})');
  });
});
