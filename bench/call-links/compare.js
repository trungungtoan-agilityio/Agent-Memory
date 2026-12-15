const fs=require("fs");
const gt=fs.readFileSync(process.argv[2],"utf8").trim().split("\n").map(l=>JSON.parse(l)).filter(g=>g.file.startsWith(process.env.PREFIX||""));
const ours=new Map();
for(const l of fs.readFileSync(process.argv[3],"utf8").trim().split("\n")){
  const [file,line,target,tf,ts,te]=l.split(" | ");
  const name=target.split(".").pop();
  ours.set(`${file}:${line}:${name}`,{tf,ts:+ts,te:+te});
}
let found=0,resolved=0,correct=0,wrong=[],missing=[];
for(const g of gt){
  const name=g.callee.split(".").pop();
  const o=ours.get(`${g.file}:${g.line}:${name}`);
  if(!o){missing.push(g);continue}
  found++;
  if(!o.tf){missing.push(g);continue}
  resolved++;
  if(o.tf===g.decl_file && g.decl_line>=o.ts-3 && g.decl_line<=o.te) correct++; else wrong.push({...g,ours:o});
}
console.log(JSON.stringify({calls:gt.length,edge_found:found,resolved,correct,recall:(correct/gt.length).toFixed(3),precision:(correct/Math.max(resolved,1)).toFixed(3)}));
if(process.argv[4]){fs.writeFileSync(process.argv[4],JSON.stringify({wrong,missing},null,1))}
