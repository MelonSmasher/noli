import { expect, test } from "bun:test";
import { activityCategory } from "./activity-category";
import { toolSections, readableOutput } from "./tool-presentation";
import { conversationRows } from "./activity";
import type { ActivityEntry } from "./activity";

test('each entry has its own category, independent of its neighbours', () => {
 const entries: ActivityEntry[] = [
  {id:'a',kind:'detail',label:'Thinking',text:'Reason',active:true},
  {id:'b',kind:'detail',label:'Note',text:'IRC · Incoming IRC message from reviewer'},
  {id:'c',kind:'detail',label:'Advisory',text:'Check permissions',severity:'concern'},
  {id:'d',kind:'detail',label:'Thinking',text:'Second thought'},
  {id:'e',kind:'detail',label:'Note',text:'A normal note about IRC configuration'},
 ];
 expect(entries.map(entry => [entry.id, activityCategory(entry)])).toEqual([
  ['a','thinking'],['b','coordination'],['c','advisor'],['d','thinking'],['e','notes'],
 ]);
});
test('skill reads have their own category without moving ordinary reads or losing status', () => {
 const tool = (id: string, name: string, args: Record<string, unknown>, state: 'done' | 'running' | 'error' = 'done'): ActivityEntry => ({
  id, kind: 'tool', block: {type:'tool_call',call_id:id,name,arguments:args,intent:null,result:state === 'running' ? null : {text:'Output',is_error:state === 'error'}},
  running: state === 'running' ? {call_id:id,name,arguments:args,output:''} : null,
 });
 const entries = [
  tool('file','functions.read',{path:'README.md'}),
  tool('skill','functions.read',{path:'skill://unlazy'},'running'),
  tool('instructions','read',{file_path:'skill://unlazy/references/gates.md:1-20'},'error'),
  tool('search','functions.grep',{path:'skill://unlazy',pattern:'gate'}),
  tool('mention','read',{path:'notes.md',i:'Reading skill://unlazy notes'}),
  tool('invalid','read',{path:null}),
 ];
 expect(entries.map(entry => [entry.id, activityCategory(entry)])).toEqual([
  ['file','tools'],['skill','skills'],['instructions','skills'],['search','tools'],['mention','tools'],['invalid','tools'],
 ]);
});
test('memory interface reads and operations stay separate from unrelated tools', () => {
 const tool = (id: string, name: string, path: string, state: 'done' | 'running' | 'error' = 'done'): ActivityEntry => ({
  id, kind: 'tool', block: {type:'tool_call',call_id:id,name,arguments:{path},intent:null,result:state === 'running' ? null : {text:'Output',is_error:state === 'error'}},
  running: state === 'running' ? {call_id:id,name,arguments:{path},output:''} : null,
 });
 const entries = [
  tool('file','functions.read','memory.md'),
  tool('docs','functions.read','xd://retain'),
  tool('retain','functions.write','xd://retain','running'),
  tool('recall','write','xd://recall','error'),
  tool('reflect','write','xd://reflect'),
  tool('selected','read','xd://recall:1-20'),
  tool('other-device','write','xd://report_issue'),
  tool('prefix','read','xd://retainer'),
  tool('nested','read','notes/xd://recall'),
  tool('search','grep','xd://reflect'),
  tool('skill','read','skill://unlazy'),
 ];
 expect(entries.map(entry => [entry.id, activityCategory(entry)])).toEqual([
  ['file','tools'],['docs','memory'],['retain','memory'],['recall','memory'],['reflect','memory'],['selected','memory'],
  ['other-device','tools'],['prefix','tools'],['nested','tools'],['search','tools'],['skill','skills'],
 ]);
});
test('finished thinking stops animating when prose begins or the draft ends', () => {
 for (const ended of [false,true]) {
  const rows = conversationRows([],[],[{messageId:'d',role:'assistant',ended,blocks:[{kind:'thinking',text:'Reason'},{kind:'text',text:'Answer'}]}]);
  expect(rows[0]?.kind === 'activity' && rows[0].entries[0]?.kind === 'detail' && rows[0].entries[0].active).toBe(false);
 }
});
test('live edits use current arguments until authoritative completion, without duplicating history', () => {
 const initial = {input:'[src/a.ts#AB12]\nPUT 1.=1:\n+const n = '};
 const latest = {input:'[src/a.ts#AB12]\nPUT 1.=1:\n+const n = 3;\n[src/b.rs#CAFE]\nCUT 2.=4'};
 const block = {type:'tool_call' as const,call_id:'edit-1',name:'functions.edit',arguments:initial,intent:null,result:null};
 const item = {id:'message',created_ms:0,binding_id:'b',entry_id:null,turn_id:null,on_path:true,body:{kind:'assistant' as const,blocks:[block],model:null,usage:null,error:null,aborted:false}};
 const running = {call_id:'edit-1',name:'functions.edit',arguments:latest,intent:null,output:''};
 const rows = conversationRows([item],[running]);
 const row = rows[0];
 if (row?.kind !== 'activity') throw new Error('Missing activity');
 expect(row.entries).toHaveLength(1);
 const entry = row.entries[0]!;
 if (entry.kind !== 'tool') throw new Error('Missing tool');
 expect(entry.block.arguments).toEqual(latest);
 expect(toolSections(entry.block.name,entry.block.arguments).map(section => section.title)).toEqual(['src/a.ts','src/b.rs']);
 expect(activityCategory(entry)).toBe('edits');
 const done = conversationRows([{...item,body:{...item.body,blocks:[{...block,arguments:latest,result:{text:'Stale anchor',is_error:true}}]}}],[running]);
 if (done[0]?.kind !== 'activity') throw new Error('Missing completed activity');
 expect(activityCategory(done[0].entries[0]!)).toBe('edits');
 const control = { ...entry, block: {...entry.block,name:'write',arguments:{path:'xd://retain'}} };
 expect(activityCategory(control)).toBe('memory');
});
test('computed edit previews replace operation text without inventing removed lines', () => {
 const input = '[src/a.ts#AB12]\nPUT 1.=1:\n+const n = 3;';
 expect(toolSections('edit',{input,perFileDiffPreview:[{path:'src/a.ts',diff:'@@ -1 +1 @@\n-const n = 1;\n+const n = 3;'},{path:'src/b.rs',error:'Stale anchor'}]})).toEqual([
  {title:'src/a.ts',text:'@@ -1 +1 @@\n-const n = 1;\n+const n = 3;',language:'typescript',diff:true},
  {title:'src/b.rs',text:'Preview unavailable: Stale anchor',language:'plaintext',diff:false},
 ]);
 expect(toolSections('edit',{input})[0]?.text).toBe('PUT 1.=1:\n+const n = 3;');
});
test('structured text output unwraps only known readable shapes and preserves unknown data', () => {
 expect(readableOutput('{"content":[{"type":"text","text":"hello"}]}')).toBe('hello');
 const unknown = '{"content":[{"type":"image","data":"abc"}]}';
 expect(readableOutput(unknown)).toBe(unknown);
 expect(readableOutput('not json')).toBe('not json');
});

test('queued-activity interruptions remain neutral while real failures retain attention', () => {
 for (const interruption of ['started', 'not_started'] as const) {
  const tool: ActivityEntry = {id:'wait',kind:'tool',block:{type:'tool_call',call_id:'wait',name:'wait',arguments:{},intent:null,result:{text:'Wait interrupted by messages.',is_error:true,interruption}},running:null};
  const failed: ActivityEntry = {...tool,id:'failed',block:{...tool.block,call_id:'failed',result:{text:'Wait interrupted by messages.',is_error:true}}};
  expect([activityCategory(tool), activityCategory(failed)]).toEqual(['waiting','waiting']);
 }
});

test('real tool errors win over paired interruption receipts on cold and cached history', () => {
 const base = {created_ms:0,binding_id:'b',entry_id:null,turn_id:null,on_path:true};
 const interrupted = {text:'Wait interrupted by messages.',is_error:true,interruption:'started' as const};
 const failure = {text:'Job output could not be read.',is_error:true};
 for (const [inline,separate,expected] of [[null,interrupted,interrupted],[interrupted,failure,failure],[failure,interrupted,failure]] as const) {
  const items = [
   {...base,id:'call',body:{kind:'assistant' as const,blocks:[{type:'tool_call' as const,call_id:'wait',name:'wait',arguments:{},intent:null,result:inline}],model:null,usage:null,error:null,aborted:false}},
   {...base,id:'receipt',body:{kind:'tool_result' as const,call_id:'wait',tool:'wait',...separate}},
  ];
  for (let pass = 0; pass < 2; pass++) {
   const rows = conversationRows(items,[]);
   const row = rows[0];
   if (row?.kind !== 'activity' || row.entries[0]?.kind !== 'tool') throw new Error('Missing wait receipt');
   expect(row.entries[0].block.result?.text).toBe(expected.text);
   expect(row.entries[0].block.result?.is_error).toBe(true);
   expect(row.entries[0].block.result?.interruption).toBe('interruption' in expected ? expected.interruption : undefined);
  }
 }
});
