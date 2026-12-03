// Liquid-metal drops: the same shader and tones as the design page (shader and tones from Argent,
// MIT; sphere shading added). Every <i class="orb" data-tone="silver"><canvas></canvas></i> on the
// page is drawn each frame. Done and paused drops hold still; the rest flow slowly.
(function(){
const rmo=matchMedia("(prefers-reduced-motion: reduce)").matches;
const NT={silver:{light:"#f8fafc",dark:"#23262b",rep:1.25,angle:68,soft:.44,disp:.03,dist:.3},gold:{light:"#ffe9a8",dark:"#6e5408",rep:1.25,angle:68,soft:.44,disp:.028,dist:.3},gunmetal:{light:"#8d949e",dark:"#121417",rep:1.4,angle:80,soft:.44,disp:.025,dist:.28},cobalt:{light:"#dbe7ff",dark:"#16244e",rep:1.25,angle:70,soft:.44,disp:.03,dist:.3},crimson:{light:"#ffd6da",dark:"#48101a",rep:1.25,angle:68,soft:.44,disp:.03,dist:.3},emerald:{light:"#caffe0",dark:"#0e3a28",rep:1.25,angle:74,soft:.44,disp:.028,dist:.28}};
window.METAL_FB={silver:"#a6acb5",gold:"#c99a1e",gunmetal:"#4a4f57",cobalt:"#4a66b4",crimson:"#9a2f39",emerald:"#2f9468"};
const VERT=`#version 300 es
void main(){vec2 pos=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(pos*2.0-1.0,0.0,1.0);}`;
const FRAG=`#version 300 es
precision highp float;
uniform vec2 u_res;uniform float u_time;uniform vec3 u_light;uniform vec3 u_dark;uniform float u_rep;uniform float u_angle;uniform float u_soft;uniform float u_disp;uniform float u_dist;
out vec4 outColor;
vec3 mod289(vec3 x){return x-floor(x*(1.0/289.0))*289.0;}
vec2 mod289(vec2 x){return x-floor(x*(1.0/289.0))*289.0;}
vec3 permute(vec3 x){return mod289(((x*34.0)+1.0)*x);}
float snoise(vec2 v){const vec4 C=vec4(0.211324865405187,0.366025403784439,-0.577350269189626,0.024390243902439);
vec2 i=floor(v+dot(v,C.yy));vec2 x0=v-i+dot(i,C.xx);vec2 i1=(x0.x>x0.y)?vec2(1.0,0.0):vec2(0.0,1.0);
vec4 x12=x0.xyxy+C.xxzz;x12.xy-=i1;i=mod289(i);
vec3 p=permute(permute(i.y+vec3(0.0,i1.y,1.0))+i.x+vec3(0.0,i1.x,1.0));
vec3 m=max(0.5-vec3(dot(x0,x0),dot(x12.xy,x12.xy),dot(x12.zw,x12.zw)),0.0);m=m*m;m=m*m;
vec3 x=2.0*fract(p*C.www)-1.0;vec3 h=abs(x)-0.5;vec3 ox=floor(x+0.5);vec3 a0=x-ox;
m*=1.79284291400159-0.85373472095314*(a0*a0+h*h);vec3 g;g.x=a0.x*x0.x+h.x*x0.y;g.yz=a0.yz*x12.xz+h.yz*x12.yw;return 130.0*dot(m,g);}
float stripe(float coord){float f=fract(coord);float tri=abs(f*2.0-1.0);return smoothstep(0.5-u_soft,0.5+u_soft,tri);}
void main(){
 vec2 p=(gl_FragCoord.xy/u_res)*2.0-1.0;
 float r=length(p);float aa=3.0/u_res.x;float a=1.0-smoothstep(1.0-aa,1.0,r);
 if(a<=0.0){outColor=vec4(0.0);return;}
 vec3 n=vec3(p,sqrt(max(0.0,1.0-r*r)));
 vec3 R=reflect(vec3(0.0,0.0,-1.0),n);
 float t=u_time;
 float nz=snoise(R.xy*0.9+vec2(0.0,-t*0.28));nz+=0.35*snoise(R.xy*1.8+vec2(t*0.1,-t*0.45));
 float c=cos(u_angle),s=sin(u_angle);vec2 rr=mat2(c,-s,s,c)*R.xy;
 float wob=nz*u_dist*0.6;
 float coord=rr.y*u_rep*1.1+wob*2.2-t*0.09;
 vec3 e;
 for(int k=0;k<3;k++){float o=(float(k)-1.0)*u_disp*0.6;
  float y=R.y+wob+o;
  float sky=smoothstep(-0.2,0.75,y);
  float hz=exp(-pow((y+0.08)*4.2,2.0));
  float v=mix(0.34,1.0,sky)-0.4*hz;
  v=mix(v,stripe(coord+o),0.42);
  e[k]=clamp(v,0.0,1.0);}
 vec3 col=mix(u_dark,u_light,e);
 col*=0.72+0.4*smoothstep(-0.9,0.9,R.y);
 vec3 L=normalize(vec3(-0.45,0.62,0.65));
 col*=0.5+0.6*max(dot(n,L),0.0);
 float fr=pow(1.0-n.z,2.2);col=mix(col,u_light*0.85,fr*0.3);
 col+=vec3(1.0)*pow(max(dot(R,L),0.0),60.0)*0.95;
 col+=u_light*0.18*pow(max(dot(R,normalize(vec3(0.55,-0.55,0.6))),0.0),14.0);
 col*=1.0-0.25*smoothstep(0.82,1.0,r);
 outColor=vec4(col*a,a);}`;
const hex=h=>{const n=parseInt(h.slice(1),16);return[(n>>16&255)/255,(n>>8&255)/255,(n&255)/255]};
const RES=128,glc=document.createElement("canvas");glc.width=glc.height=RES;
const gl=glc.getContext("webgl2",{preserveDrawingBuffer:true,premultipliedAlpha:true,alpha:true});
if(gl){
 const sh=(t,src)=>{const o=gl.createShader(t);gl.shaderSource(o,src);gl.compileShader(o);return gl.getShaderParameter(o,gl.COMPILE_STATUS)?o:null};
 const vs=sh(gl.VERTEX_SHADER,VERT),fs=sh(gl.FRAGMENT_SHADER,FRAG);
 if(vs&&fs){
  const pr=gl.createProgram();gl.attachShader(pr,vs);gl.attachShader(pr,fs);gl.linkProgram(pr);gl.useProgram(pr);gl.viewport(0,0,RES,RES);gl.clearColor(0,0,0,0);
  const U={};["u_res","u_time","u_light","u_dark","u_rep","u_angle","u_soft","u_disp","u_dist"].forEach(k=>U[k]=gl.getUniformLocation(pr,k));
  gl.uniform2f(U.u_res,RES,RES);
  const seeds=new WeakMap();let T=0,last=performance.now(),visible=true;
  
  function frame(now){
   const dt=Math.min(.05,(now-last)/1000);last=now;T+=rmo?0:dt*.9;
   if(visible)document.querySelectorAll(".orb[data-tone]").forEach(o=>{
    const cv=o.querySelector("canvas");if(!cv||!o.offsetWidth)return;
    const tone=o.dataset.tone,p=NT[tone],still=rmo||tone==="emerald"||tone==="gunmetal";
    let sd=seeds.get(o);if(!sd){sd={s:Math.random()*40,tone:"",ctx:cv.getContext("2d")};seeds.set(o,sd);o.classList.add("gl")}
    const px=Math.min(160,Math.max(24,Math.round(o.offsetWidth*Math.min(devicePixelRatio||1,2))));
    if(cv.width!==px){cv.width=cv.height=px;sd.tone=""}
    if(still&&sd.tone===tone)return;
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform1f(U.u_time,sd.s+(still?0:T));gl.uniform3fv(U.u_light,hex(p.light));gl.uniform3fv(U.u_dark,hex(p.dark));
    gl.uniform1f(U.u_rep,p.rep);gl.uniform1f(U.u_angle,(p.angle+sd.s*3)*Math.PI/180);gl.uniform1f(U.u_soft,p.soft);gl.uniform1f(U.u_disp,p.disp);gl.uniform1f(U.u_dist,p.dist);
    gl.drawArrays(gl.TRIANGLES,0,3);sd.ctx.clearRect(0,0,px,px);sd.ctx.drawImage(glc,0,0,px,px);sd.tone=tone;
   });
   requestAnimationFrame(frame);
  }
  requestAnimationFrame(frame);
 }
}

})();
