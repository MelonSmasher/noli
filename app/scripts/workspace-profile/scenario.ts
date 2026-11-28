#!/usr/bin/env bun
// Deterministic external edits target only the disposable fixture checkout.
import { join, resolve } from 'node:path';
const [fixturePath,scenario]=process.argv.slice(2);if(!fixturePath||!scenario)throw Error('bun scenario.ts <fixture.json> <edit|same-numstat|branch|commit|remote|tool|failure|recover>');
const fixture=await Bun.file(resolve(fixturePath)).json();
if(typeof fixture.root!=='string'||typeof fixture.repo!=='string')throw Error('Invalid fixture');
const repo=fixture.repo;
switch(scenario){
 case 'edit':await Bun.write(join(repo,'tracked.md'),'# External edited checkout\n');break;
 case 'same-numstat':await Bun.write(join(repo,'tracked.md'),'# Different edited checkout\n');break;
 case 'branch':{const child=Bun.spawn(['git','-C',repo,'switch','-c','profile-external-branch'],{stdout:'inherit',stderr:'inherit'});if(await child.exited)throw Error('branch failed');break;}
 case 'commit':{for(const argv of [['add','.'],['commit','-m','External profile commit']]){const child=Bun.spawn(['git','-C',repo,...argv],{stdout:'inherit',stderr:'inherit'});if(await child.exited)throw Error('commit failed');}break;}
 case 'remote':{const child=Bun.spawn(['git','-C',repo,'remote','add','profile','https://example.invalid/profile/repository.git'],{stdout:'inherit',stderr:'inherit'});if(await child.exited)throw Error('remote failed');break;}
 case 'tool':await Bun.write(join(fixture.root,'tool'),'tool');break;
 case 'config':{for(const argv of [['config','--local','noli.remote.profile.provider','gitlab'],['config','--local','noli.remote.profile.webUrl','https://example.invalid/group/mapped']]){const child=Bun.spawn(['git','-C',repo,...argv],{stdout:'inherit',stderr:'inherit'});if(await child.exited)throw Error('config failed');}break;}
 case 'git-hide':{const child=Bun.spawn(['mv',join(repo,'.git'),join(fixture.root,'git-profile-hidden')]);if(await child.exited)throw Error('Git identity change failed');break;}
 case 'git-recover':{const child=Bun.spawn(['mv',join(fixture.root,'git-profile-hidden'),join(repo,'.git')]);if(await child.exited)throw Error('Git identity recovery failed');break;}
 case 'failure':{const child=Bun.spawn(['git','-C',repo,'config','--local','noli.remote.profile.provider','invalid'],{stdout:'inherit',stderr:'inherit'});if(await child.exited)throw Error('failure setup failed');break;}
 case 'recover':{const child=Bun.spawn(['git','-C',repo,'config','--local','noli.remote.profile.provider','gitlab'],{stdout:'inherit',stderr:'inherit'});if(await child.exited)throw Error('recovery failed');break;}
 default:throw Error('Unknown scenario');
}
console.log(JSON.stringify({scenario,at:Date.now(),repo,fixture:resolve(fixturePath)}));
