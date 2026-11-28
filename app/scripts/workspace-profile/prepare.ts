#!/usr/bin/env bun
// Reuse actual marked entrypoint instrumentation, then expose the production store for scenarios.
import { resolve, join } from 'node:path';
const [source,destination]=process.argv.slice(2);if(!source||!destination)throw Error('bun prepare.ts <source-app> <new-destination-app>');
const processHandle=Bun.spawn([process.execPath,join(import.meta.dir,'../background-profile/prepare.ts'),resolve(source),resolve(destination)],{stdout:'inherit',stderr:'inherit'});
if(await processHandle.exited!==0)throw Error('Instrumented app preparation failed');
const storePath=join(resolve(destination),'src/lib/store.svelte.ts');
const original=await Bun.file(storePath).text();
await Bun.write(storePath,original+'\nif (typeof window !== "undefined") Object.defineProperty(window, "__workspaceStore", { value: store });\n');
