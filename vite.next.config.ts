import {defineConfig} from "vite";
import {resolve} from "node:path";

const root=resolve(__dirname,"workbench-next");
export default defineConfig({
  root,
  build:{outDir:resolve(__dirname,"dist-next"),assetsInlineLimit:0},
  plugins:[{
    name:"isolate-business-styles", enforce:"pre",
    transform(css,id){
      if (/\/ui\/[^?]+\.css$/.test(id.replaceAll("\\","/")) && !/\/ui\/short-queue\.css$/.test(id.replaceAll("\\","/")))
        return {code:"@scope (.business-content) {\n"+css.replace(/:root\b/g,":scope")+"\n}",map:null};
    },
    configureServer(server){
      server.middlewares.use((req,res,next)=>{
        if (/^\/api(?:\/|\?|$)/.test(req.url||"") && !["GET","HEAD"].includes(req.method||"")){
          res.writeHead(405,{"Content-Type":"application/json; charset=utf-8","Allow":"GET, HEAD"});
          res.end(JSON.stringify({error:"并行验收入口仅可读取数据。"}));return;
        }
        next();
      });
    }
  }],
  server:{host:"127.0.0.1",port:5184,strictPort:true,
    fs:{allow:[root,resolve(__dirname,"ui"),resolve(__dirname,"node_modules")]},
    proxy:{"/api":{target:process.env.WORKBENCH_DEV_URL || "http://127.0.0.1:8877",changeOrigin:true}}}
});
