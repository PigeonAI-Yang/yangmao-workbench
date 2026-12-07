import React from "react";
import {glyphs} from "./glyphs";

export function Icon({name}:{name:string}){
  return <span className="i" aria-hidden="true"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" dangerouslySetInnerHTML={{__html:glyphs[name]||glyphs.file}}/></span>
}
