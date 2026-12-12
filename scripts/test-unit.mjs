import {readdirSync} from 'node:fs';
import {join,relative,resolve} from 'node:path';
import {spawnSync} from 'node:child_process';
const root=resolve('tests');
function collect(dir){const out=[];for(const entry of readdirSync(dir,{withFileTypes:true})){const path=join(dir,entry.name);if(entry.isDirectory())out.push(...collect(path));else if(entry.name.endsWith('.test.ts'))out.push(path);}return out;}
const files=collect(root).sort();
if(!files.length){console.error('test:unit: 未找到 tests/**/*.test.ts');process.exit(1);}
let failed=0;
for(const file of files){
 const result=spawnSync(process.execPath,['--experimental-strip-types',file],{stdio:'inherit'});
 if(result.error)console.error(`test:unit: 无法运行 ${file}: ${result.error.message}`);
 const ok=!result.error&&result.status===0;
 if(!ok)failed+=1;
 console.log(`${ok?'ok':'FAIL'} ${relative(process.cwd(),file).replace(/\\/g,'/')}${ok?'':`（退出码 ${result.error?'spawn error':result.status??result.signal}）`}`);
}
console.log(`test:unit: ${files.length-failed}/${files.length} 通过`);
process.exit(failed?1:0);
