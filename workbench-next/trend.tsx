import React,{useEffect,useRef} from "react";

export type Point={time:number; label:string; value:number};
export function Trend({name,points,theme}:{name:string;points:Point[];theme:string}){
  const ref=useRef<HTMLCanvasElement>(null),tip=useRef<HTMLOutputElement>(null);
  useEffect(()=>{
    const c=ref.current,ctx=c?.getContext("2d"),out=tip.current;
    if(!c||!ctx||!out||!points.length)return;
    let active=-1,xs:number[]=[];
    const fmt=(v:number)=>v.toLocaleString("zh-CN",{maximumFractionDigits:2});
    const draw=()=>{
      const {width:w,height:h}=c.getBoundingClientRect();if(!w||!h)return;
      const dpr=devicePixelRatio||1;c.width=Math.round(w*dpr);c.height=Math.round(h*dpr);ctx.setTransform(c.width/w,0,0,c.height/h,0,0);
      const st=getComputedStyle(c),color=(s:string)=>st.getPropertyValue(s).trim();ctx.font="12px "+st.fontFamily;
      const values=points.map(p=>p.value),lo=Math.min(...values),hi=Math.max(...values),pad=Math.max((hi-lo)*.12,Math.abs(lo)*.015,1);
      const min=Math.max(lo>=0?0:-Infinity,lo-pad),max=hi+pad;
      const left=Math.ceil(Math.max(ctx.measureText(fmt(max)).width,ctx.measureText(fmt(min)).width))+9,right=Math.max(left+1,w-8),top=12,bottom=h-27;
      const y=(v:number)=>bottom-(v-min)/(max-min)*(bottom-top);
      // Use readable axis intervals without rounding the samples themselves.
      const target=(max-min)/3,base=10**Math.floor(Math.log10(target));
      const counts=values.every(Number.isInteger);
      const step=Math.max(counts?1:0,([1,2,2.5,5,10].find(n=>n*base>=target&&(!counts||Number.isInteger(n*base)))??10)*base);
      const ticks=Array.from({length:Math.max(0,Math.floor(max/step)-Math.ceil(min/step)+1)},(_,i)=>(Math.ceil(min/step)+i)*step);
      for(const v of ticks){ctx.strokeStyle=color("--line");ctx.beginPath();ctx.moveTo(left,y(v));ctx.lineTo(right,y(v));ctx.stroke();ctx.textAlign="right";ctx.textBaseline="middle";ctx.fillStyle=st.color;ctx.fillText(fmt(v),left-5,y(v))}
      const first=points[0].time,last=points[points.length-1].time;xs=points.map(p=>last===first?(left+right)/2:left+(right-left)*(p.time-first)/(last-first));
      const accent=color("--chart-accent")||color("--accent");if(/^#[0-9a-f]{6}$/i.test(accent)&&points.length>1){const g=ctx.createLinearGradient(0,top,0,bottom);g.addColorStop(0,accent+"38");g.addColorStop(1,accent+"00");ctx.fillStyle=g;ctx.beginPath();ctx.moveTo(xs[0],bottom);points.forEach((p,i)=>ctx.lineTo(xs[i],y(p.value)));ctx.lineTo(xs[xs.length-1],bottom);ctx.closePath();ctx.fill()}
       ctx.lineWidth=accent?2.5:2;ctx.lineJoin="round";ctx.strokeStyle=accent||color("--link");ctx.beginPath();points.forEach((p,i)=>{if(i)ctx.lineTo(xs[i],y(p.value));else ctx.moveTo(xs[i],y(p.value))});ctx.stroke();
      let prev=-Infinity;
      points.forEach((p,i)=>{ctx.beginPath();const end=i===points.length-1;if(end&&accent){ctx.save();ctx.globalAlpha=.22;ctx.fillStyle=accent;ctx.beginPath();ctx.arc(xs[i],y(p.value),9,0,2*Math.PI);ctx.fill();ctx.restore();ctx.beginPath()}ctx.arc(xs[i],y(p.value),active===i||end?5:3.5,0,2*Math.PI);ctx.fillStyle=active===i||end?(accent||color("--link")):color("--panel");ctx.fill();ctx.stroke();
        const width=ctx.measureText(p.label).width,x=Math.max(0,Math.min(w-width,xs[i]-width/2));
        if(x>=prev+5){ctx.fillStyle=st.color;ctx.textAlign="left";ctx.textBaseline="bottom";ctx.fillText(p.label,x,h-2);prev=x+width}
      });
      out.hidden=active<0;out.textContent=active<0?"":points[active].label+" · "+fmt(points[active].value);
    };
    const set=(i:number)=>{if(i!==active){active=i;draw()}};
    c.onpointermove=e=>{const x=e.clientX-c.getBoundingClientRect().left;if(xs.length)set(xs.reduce((a,b,i)=>Math.abs(xs[a]-x)<Math.abs(b-x)?a:i,0))};
    c.onblur=c.onpointerleave=()=>set(-1);
    c.onkeydown=e=>{if(e.key==="Escape")set(-1);if(["ArrowRight","ArrowLeft"].includes(e.key)){e.preventDefault();set(Math.max(0,Math.min(points.length-1,active+(e.key==="ArrowRight"?1:-1))))}};
    const size=new ResizeObserver(draw);size.observe(c);draw();return ()=>{size.disconnect();c.onpointermove=c.onblur=c.onpointerleave=c.onkeydown=null};
  },[points,name,theme]);
  return <figure className="chart-figure"><canvas tabIndex={0} ref={ref} role="img" aria-label={name+"。"+points.map(p=>p.label+"："+p.value).join("；")}/><output ref={tip} className="chart-value" hidden/></figure>
}
