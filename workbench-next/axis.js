export function mountAxis(root, range, endDay){
 let manual=null;
 const list=root.querySelector(".chronicle");
 if(!list?.children.length)return;
 const scroller=root.querySelector(".chrono-viewport"),stops=[...list.children],motion=matchMedia("(prefers-reduced-motion: reduce)");
 const weekly=range==="周",levels=weekly?[360,720,1440]:[15,30,60];
 const paper=list.closest(".chrono-paper"),slider=root.querySelector("input[type=range]"),controls=slider.parentElement,fitButton=controls.querySelector("button");
 const times=stops.map(el=>Number(el.dataset.minute));
 const start=weekly?endDay-7*1440:Math.floor(times[0]/levels[0])*levels[0];
 const end=weekly?endDay:Math.ceil(times.at(-1)/levels[0])*levels[0],span=Math.max(levels[0],end-start);
 let current,fitDensity,minDensity,maxDensity,tween=0,gesture=null,dragging=false;
 function measure(){
   const available=Math.max(1,scroller.clientHeight-(scroller.clientHeight<=480?22:40)-48);
   fitDensity=available/span;
   if(weekly){
     const single=matchMedia("(max-width:740px)").matches;
     const tallest=Math.max(...stops.map(el=>{const h=[...el.querySelectorAll("button")].map(b=>b.offsetHeight);return (single?h.reduce((a,b)=>a+b,0):Math.max(...h))+6;}));
     fitDensity=Math.max(fitDensity,tallest/1440);
   }
   minDensity=Math.min(fitDensity,112/levels.at(-1));maxDensity=Math.max(fitDensity*1.01,112/levels[0]);
 }
 function layout(density){
   current=density;
   const single=matchMedia("(max-width:740px)").matches;
   const step=levels.find(n=>n*density>=72)??levels.at(-1);
   list.style.height=(span*density)+"px";
   stops.forEach((el,i)=>{el.style.top=((times[i]-start)*density)+"px";if(weekly)el.style.height=1440*density+"px";});
   const ticks=document.createDocumentFragment();
   for(let t=Math.ceil(start/step)*step;t<=end;t+=step){
     if(weekly&&t===end)break;
     const mid=t%1440,clock=String(Math.floor(mid/60)).padStart(2,"0")+":"+String(mid%60).padStart(2,"0");
     const label=weekly&&mid===0?new Date(t*60000).toISOString().slice(5,10).replace("-","/"):clock;
     const tick=document.createElement("span");tick.className="chrono-tick";tick.style.top=(t-start)*density+"px";
     tick.textContent=label;ticks.append(tick);
   }
   list.previousElementSibling.replaceChildren(ticks);
   const caption=(step===1440?"1 天":step>=60?step/60+" 小时":step+" 分钟")+" / 格";
   controls.querySelector("output").textContent=caption;
   slider.setAttribute("aria-valuetext",caption+"，缩放 "+slider.value+"%");
 const lastBottom=new Map();
 if(!list.classList.contains("by-day"))for(const stop of stops){
   for(const entry of stop.querySelectorAll(".chrono-entry")){
     const side=single?"one":entry.classList.contains("left")?"left":"right";
     const h=entry.offsetHeight,y=stop.offsetTop-h/2;
     const shift=Math.max(0,(lastBottom.get(side)??-Infinity)+6-y);
     entry.style.setProperty("--shift",shift+"px");entry.classList.toggle("shifted",shift>0);
     lastBottom.set(side,y+h+shift);
   }
 }
   if(!weekly){
     const overflow=Math.max(0,...lastBottom.values())-span*density;
     paper.style.setProperty("--tail",Math.max(48,Math.ceil(overflow)+4)+"px");
   }
 }
 let frame=0;
 function paint(){
   frame=0;
   const start=stops[0].offsetTop+stops[0].offsetHeight/2;
   const centers=stops.map(el=>el.offsetTop+el.offsetHeight/2-start);
   const length=centers[centers.length-1],max=scroller.scrollHeight-scroller.clientHeight;
   const fraction=max<=1||motion.matches?1:Math.min(1,Math.max(0,scroller.scrollTop/max));
   list.style.setProperty("--start",start+"px");list.style.setProperty("--length",length+"px");
   list.style.setProperty("--progress",fraction);
   stops.forEach((el,i)=>el.classList.toggle("reached",centers[i]<=length*fraction+1));
 }
 function queue(){if(!frame)frame=requestAnimationFrame(paint);}
 const center=el=>{const r=el.getBoundingClientRect();return r.top+r.height/2;};
 function readAnchor(){
   const middle=center(scroller),nodes=stops.map(el=>el.querySelector(".chrono-dot"));
   const focused=document.activeElement?.closest(".chrono-stop");
   const node=focused?.querySelector(".chrono-dot")||nodes.reduce((a,b)=>Math.abs(center(a)-middle)<=Math.abs(center(b)-middle)?a:b);
   return {node,y:center(node)};
 }
 function pin(anchor){
   let target=scroller.scrollTop+center(anchor.node)-anchor.y;
   if(target<0){paper.style.paddingTop=(parseFloat(getComputedStyle(paper).paddingTop)-target)+"px";target=0;}
   const extra=target-(scroller.scrollHeight-scroller.clientHeight);
   if(extra>0)paper.style.paddingBottom=(parseFloat(getComputedStyle(paper).paddingBottom)+extra+1)+"px";
   scroller.scrollTop=target;
 }
 const position=d=>Math.round(100*Math.log(d/minDensity)/Math.log(maxDensity/minDensity));
 function resize(){
   measure();const d=manual==null?fitDensity:Math.min(maxDensity,Math.max(minDensity,manual));
   slider.value=position(d);layout(d);queue();
 }
 function glide(target,anchor){
   cancelAnimationFrame(tween);
   const from=current,startTime=performance.now(),scroll=scroller.scrollTop;
   const base=getComputedStyle(paper),pt=parseFloat(base.paddingTop),pb=parseFloat(base.paddingBottom);
   const normalTop=scroller.clientHeight<=480?22:40;
   function next(now){
     const t=motion.matches?1:Math.min(1,Math.max(0,(now-startTime)/180)),k=1-(1-t)**3;
     layout(from+(target-from)*k);
     if(anchor){
       // The painted axis also contributes to scrollHeight; shorten it before clamping the anchor.
       paint();pin(anchor);
     }
     else{
       paper.style.paddingTop=t===1?"":(pt+(normalTop-pt)*k)+"px";
       paper.style.paddingBottom=t===1?"":(pb+((parseFloat(paper.style.getPropertyValue("--tail"))||48)-pb)*k)+"px";
       scroller.scrollTop=scroll*(1-k);slider.value=position(current);
     }
     paint();
     if(t<1)tween=requestAnimationFrame(next);
     else{tween=0;if(!dragging)gesture=null;}
   }
   next(startTime);
 }
 fitButton.setAttribute("aria-pressed","true");
 slider.onpointerdown=()=>{dragging=true;gesture=readAnchor();};
 const endDrag=()=>{dragging=false;if(!tween)gesture=null;};
 slider.onpointerup=slider.onpointercancel=slider.onlostpointercapture=endDrag;
 slider.oninput=()=>{
   gesture??=readAnchor();
   const d=minDensity*(maxDensity/minDensity)**(Number(slider.value)/100);
   manual=d;
   fitButton.setAttribute("aria-pressed","false");glide(d,gesture);
 };
 fitButton.onclick=()=>{
   gesture=null;manual=null;
   fitButton.setAttribute("aria-pressed","true");glide(fitDensity,null);
 };
 resize();list.classList.add("tracing");
 let previousHeight=scroller.clientHeight,previousWidth=scroller.clientWidth;
 const observer=new ResizeObserver(()=>{if(previousHeight===scroller.clientHeight&&previousWidth===scroller.clientWidth)return;
   previousHeight=scroller.clientHeight;previousWidth=scroller.clientWidth;cancelAnimationFrame(tween);tween=0;gesture=null;resize();});
 observer.observe(scroller);
 scroller.addEventListener("scroll",queue,{passive:true});motion.addEventListener("change",queue);
 return ()=>{cancelAnimationFrame(tween);cancelAnimationFrame(frame);observer.disconnect();scroller.removeEventListener("scroll",queue);motion.removeEventListener("change",queue);};
}
