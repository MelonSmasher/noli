#!/usr/bin/env bun
// strace -f -ttt -T -s4096 -e trace=execve output: count only successful real execs.
import { resolve, join } from 'node:path';
const [traceArg,captureArg]=process.argv.slice(2);if(!traceArg||!captureArg)throw Error('bun analyze.ts <exec.log> <capture-directory>');
const trace=await Bun.file(resolve(traceArg)).text(),captures=resolve(captureArg);
const unfinished=new Map<string,string>(); const exits=new Map<number,{at:number;code:number}>(); const lines:string[]=[];
for(const line of trace.split('\n')){
 const prefix=line.match(/^\s*(\d+)\s+(\d+\.\d+)\s+/);if(!prefix)continue;
 if(line.includes('execve(')&&line.endsWith('<unfinished ...>')){unfinished.set(prefix[1],line.slice(0,-'<unfinished ...>'.length));continue;}
 if(line.includes('<... execve resumed>')){const start=unfinished.get(prefix[1]);unfinished.delete(prefix[1]);if(start)lines.push(start+line.slice(line.indexOf('<... execve resumed>')+'<... execve resumed>'.length));continue;}
 const exit=line.match(/\+\+\+ exited with (\d+) \+\+\+/);if(exit)exits.set(Number(prefix[1]),{at:Number(prefix[2])*1000,code:Number(exit[1])});
 lines.push(line);
}
const executions=lines.flatMap(line=>{
 const match=line.match(/^\s*(\d+)\s+(\d+\.\d+)\s+execve\("([^"]+)",\s*\[(.*?)\].*?= 0(?:\s+<([\d.]+)>)?$/);
 if(!match)return [];const argv=[...match[4].matchAll(/"((?:[^"\\]|\\.)*)"/g)].map(m=>m[1]);
 const pid=Number(match[1]),at=Number(match[2])*1000,exit=exits.get(pid);
 return [{pid,at,path:match[3],argv,execveMs:Number(match[5]||0)*1000,wallMs:exit?exit.at-at:null,exitCode:exit?.code??null,raw:line}];
});
const windows=[];
for(const mode of ['idle','background']){
 const {summary,report:renderer}=await Bun.file(join(captures,mode+'.json')).json();
 const selected=executions.filter(e=>e.at>=summary.started&&e.at<=summary.ended);
 const git=selected.filter(e=>e.path.split('/').at(-1)==='git');const forge=selected.filter(e=>['gh','glab'].includes(e.path.split('/').at(-1)||''));
 const frequencies:Record<string,number>={};for(const e of git){const args=e.argv.slice(1);if(args[0]==='-C')args.splice(0,2);const key=args.join(' ');frequencies[key]=(frequencies[key]||0)+1;}
 const gitWallTiming:Record<string,{count:number;totalMs:number;maxMs:number}>={};for(const e of git){if(e.wallMs===null)continue;const args=e.argv.slice(1);if(args[0]==='-C')args.splice(0,2);const key=args.join(' ');const timing=gitWallTiming[key]??={count:0,totalMs:0,maxMs:0};timing.count++;timing.totalMs+=e.wallMs;timing.maxMs=Math.max(timing.maxMs,e.wallMs);}
 const rpcLatencyMs:number[]=[];const requestStarts=new Map<number,number>();
 for(const entry of renderer.log){if(entry.direction==='send' && entry.message.type==='request' && entry.message.request.command.command==='workspace.git')requestStarts.set(entry.message.id,entry.at);if(entry.direction==='receive' && entry.message.type==='result' && requestStarts.has(entry.message.id))rpcLatencyMs.push(entry.at-requestStarts.get(entry.message.id)!);}
 const result={...summary,successfulGitExecs:git.length,successfulForgeExecs:forge.length,otherSuccessfulExecs:selected.length-git.length-forge.length,gitArgvFrequencies:frequencies,gitWallTiming,workspaceGitRpcLatencyMs:rpcLatencyMs,executions:selected};windows.push(result);
}
const report={trace:resolve(traceArg),captures,successfulExecsTotal:executions.length,windows,timingLimit:'execveMs measures kernel exec transition; wallMs is successful execve timestamp to same PID exit (includes any descendant wait); renderer RPC timestamps measure whole server request latency. Global server sweeps included, not falsely attributed to workspace RPC.'};
await Bun.write(join(captures,'analysis.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report.windows.map(({executions,...window})=>window),null,2));
