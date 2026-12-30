#!/usr/bin/env python3
"""Compile each classic script and link it into the three-mode Rust test."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

# Each row gives source, completion (or exception and position) and the final
# global counter. -1 means no counter should have been installed.
CASES = {
    "intl-locale": (
        'let loc=new Intl.Locale("iw-il-u-kn");loc.language==="he"&&loc.numeric'
        '&&"i".toLocaleUpperCase("tr")==="İ"', "Boolean(true)", -1),
    "intl-segment": (
        'let parts=new Intl.Segmenter("en").segment("a\\u0301b");'
        'parts.containing(1).index===0&&[...parts].length===2', "Boolean(true)", -1),
    "intl-collation-list": (
        'let cmp=new Intl.Collator("en",{numeric:true}).compare;'
        'new Intl.ListFormat("en-US").format(["x10","x2"].sort(cmp))==="x2 and x10"',
        "Boolean(true)", -1),
    "intl-numbers": (
        'new Intl.NumberFormat("en",{useGrouping:false}).format(9007199254740993n)==="9007199254740993"'
        '&&new Intl.PluralRules("ar").select(2)==="two"', "Boolean(true)", -1),
    "intl-duration": (
        'new Intl.DurationFormat("en",{style:"digital"}).format({hours:1,minutes:2,seconds:3})==="1:02:03"'
        '&&new Intl.RelativeTimeFormat("en",{numeric:"auto"}).format(-1,"day")==="yesterday"'
        '&&new Intl.DisplayNames("en",{type:"region"}).of("JP")==="Japan"', "Boolean(true)", -1),
    "temporal-era": (
        'Temporal.PlainDate.from({era:"bce",eraYear:1,month:1,day:1,calendar:"gregory"}).year',
        "number:0", -1),
    "arithmetic": ("40+2", "number:42", -1),
    "register-product-zero": ("Object.is(0*(-1),-0)&&Object.is(-42*0,-0)", "Boolean(true)", -1),
    "register-shifts": (
        "(-1>>>0)===4294967295 && (-4>>33)===-2 && (3<<-1)===-2147483648"
        " && (17^5)===20 && (8|1)===9 && (~42)===-43 && (42&15)===10",
        "Boolean(true)", -1),
    "register-bit-coercion": (
        "(4294967298.75&3)===2 && (7n^3n)===4n && ('5'<<2)===20 && (NaN|42)===42",
        "Boolean(true)", -1),
    "register-mixed": (
        "let a=0.25,b=2147483647; a+=b; b++; a===2147483647.25&&b===2147483648"
        " && !(0/0<=a) && 1/(-0)===-Infinity", "Boolean(true)", -1),
    "register-branches": (
        "var hits=0; let x=null; if((x??true) && !(false??true))hits++;"
        "if((undefined??2)>1)hits++; hits", "number:2", 2),
    "signed-zero": ("-0", "number:-0", -1),
    "nan": ("0/0", "number:NaN", -1),
    "numeric-update": (
        "let a=2147483647,b=-2147483648,c=42n,d=-0;"
        "a++; b--; c--; let old=d++;"
        "a===2147483648&&b===-2147483649&&c===41n&&Object.is(old,-0)&&d===1",
        "Boolean(true)", -1),
    "overflow": ("2147483647 + 1", "number:2147483648", -1),
    "string": ('"4"+2', "string:[52, 50]", -1),
    "utf16": (r'"\uD800"+"a"', "string:[55296, 97]", -1),
    "bigint": ("41n+1n", "bigint:42", -1),
    "nullish": ("null ?? 42", "number:42", -1),
    "branch": ("var hits=0; false && hits++; hits===0", "Boolean(true)", 0),
    "loop": ("var hits=0; for(let i=0;i<7;i++) hits+=i; hits*2", "number:42", 21),
    "throw": ("var hits=0; hits++;\n1n+2; hits++;", "TypeError:2:1", 1),
    "tdz": ("var hits=5;\nx; let x=1;", "ReferenceError:2:1", 5),
}


# Include the main entry at index zero. A resumed caller is not a new entry.
CALLS = {
    "intl-dates": (
        'const f=new Intl.DateTimeFormat("en",{hour:"numeric",minute:"numeric",hour12:false,timeZone:"+05:30"});'
        'f.format(0)==="05:30"&&f.format(new Temporal.PlainTime(1,2))==="01:02"'
        '&&f.formatRangeToParts(0,0).every(p=>p.source==="shared")', "Boolean(true)", -1, [1, 3]),
    "literal-test": (
        'function count(s,n){let c=0;for(let i=0;i<n;i++)c+=/a(b+)c/g.test(s);return c}'
        'let ok=count("zaabbc",1024)===1024&&RegExp.$1==="bb";'
        'let old=RegExp.prototype.exec;var hits=0;'
        'RegExp.prototype.exec=function(s){hits++;return old.call(this,s)};'
        'ok&&count("abc",350)===350', "Boolean(true)", 350, [1, 2, 350]),
    "register-reentry": (
        "var hits=0; let x={valueOf(){hits++;return 39}};"
        "((x|1)+3)===42 && hits===1", "Boolean(true)", 1, [1, 1]),
    "declaration": ("var hits=0; hits+=f(10); hits+=f(11); function f(x){return x*2} hits",
                    "number:42", 42, [1, 2]),
    "arguments": ("function f(x,y){return x+(y??2)} f(20)+f(19,1,0)", "number:42", -1, [1, 2]),
    "dynamic": ("function apply(f,x){return f(x)} const twice=x=>x*2; apply(twice,21)",
                "number:42", -1, [1, 1, 1]),
    "loop-call": ("function f(n){return n+1} var hits=0; for(let i=0;i<6;i++) hits+=f(i)*2; hits",
                  "number:42", 42, [1, 6]),
    "default": ("function add(x,y=2){return x+y} add(40)", "number:42", -1, [1, 1]),
    "named": ("const f=function self(n){if(n<1)return 40;return self(n-1)+1}; f(2)",
              "number:42", -1, [1, 3]),
    "bridge": ("function add(x){return x+2} bridge(add,40)", "number:42", -1, [1, 1]),
    "builtin": ('function f(x){return Number(x)+2} f("40")', "number:42", -1, [1, 1]),
    "mutual": ("function a(n){if(n<1)return 42;return b(n-1)} function b(n){return a(n)} a(3)",
               "number:42", -1, [1, 4, 3]),
    "nested-throw": ("function inner(x){\nreturn x+2}\nfunction middle(){return inner(1n)} middle()",
                     "TypeError:2:8", -1, [1, 1, 1]),
}
# The extra counters are totals over all functions in the object.
# The two native backends must also agree per function for every script.
PROPERTIES = {
    "large-literal": ("var a=[" + "{x:40,y:2}," * 2048 + "]; a[2047].x+a[0].y",
                      "number:42", -1, [1]),
    "branch-literal": ("function f(b){return {x:b?40:1,y:2}} f(true).x+f(false).y",
                       "number:42", -1, [1, 2]),
    "named-ic": ("var o={x:40}; for(let i=0;i<2;i++)o.x=o.x+1; o.x",
                 "number:42", -1, [1]),
    "dense-ic": ("var a=[10,20]; for(let i=0;i<2;i++)a[i]=a[i]+6; a[0]+a[1]",
                 "number:42", -1, [1]),
    "two-shapes": ("function get(o){return o.x} var o={x:1},p={y:0,x:20};"
                   "get(o)+get(p)+get(o)+get(p)", "number:42", -1, [1, 4]),
    "keys": ('function read(o,k){return o[k]} var o={x:10,y:11};'
             'read(o,"x")+read(o,"y")+read(o,"y")+read(o,"x")', "number:42", -1, [1, 4]),
    "method": ("var o={x:40,add(n){return this.x+n}}; o.add(2)", "number:42", -1, [1, 1]),
    "accessors": ("var o={y:20,get x(){return this.y+1},set x(v){this.y=v}};o.x=41;o.x",
                  "number:42", -1, [1, 1, 1]),
    "computed": ('var key="x"; var o={[key]:40}; o[key]+=2; o.x', "number:42", -1, [1]),
    "object-spread": ("var o={x:40}; var y={...o,other:2}; y.x+y.other", "number:42", -1, [1]),
    "prototype": ('var p={x:40},o={__proto__:p,x:1}; delete o.x; ("x" in o)?o.x+2:0',
                  "number:42", -1, [1]),
    "holes": ("var a=[1,,3]; var hits=1 in a?1:0; a[1]=38; a[0]+a[1]+a[2]", "number:42", 0, [1]),
    "length": ("var a=[1,2,3];a.length=1; a[2]=40;a.length+a[2]-1", "number:42", -1, [1]),
    "push": ("var a=[20,20]; a.push(2); a[0]+a[1]+a[2]", "number:42", -1, [1]),
    "symbol": ("var o={x:40}; var s=Symbol();o[s]=2; o[s]+o.x", "number:42", -1, [1]),
    "strict-write": ('"use strict"; var o=Object.freeze({x:1});\no.x=2', "TypeError:2:1", -1, [1]),
    "null-base": ("function f(o){return o.x} f(null)", "TypeError:1:22", -1, [1, 1]),
    "allocation-loop": ("var hits=0; for(let i=0;i<2000;i++){let x={value:i};"
                        "let a=[x]; hits+=a[0].value} hits", "number:1999000", 1999000, [1]),
}
# Each row has an independent expected result and per-body entry counts.
# A catch or finally continuation must resume the same native invocation.
UNWIND = {
    "escaped-closure": ("function make(x){return function inc(n){x+=n;return x}}"
                        "var next=make(39);next(1);next(2)", "number:42", -1, [1, 1, 2]),
    "siblings": ("function make(){let x=40;return {inc(){x++},read(){return x}}}"
                 "var pair=make();pair.inc();pair.inc();pair.read()", "number:42", -1, [1, 1, 2, 1]),
    "transitive": ("function make(x){return y=>z=>x+y+z} make(39)(1)(2)",
                   "number:42", -1, [1, 1, 1, 1]),
    "distinct-cells": ("function make(x){return ()=>++x} var a=make(8),b=make(22);a()+b()+a()",
                       "number:42", -1, [1, 2, 3]),
    "loop-cells": ("var a=[];for(let i=0;i<3;i++)a.push(()=>i); a[0]()+10*a[1]()+16*a[2]()",
                   "number:42", -1, [1, 3]),
    "lexical-this": ("var o={x:40,make(y){return ()=>this.x+y}};var f=o.make(2);f()",
                     "number:42", -1, [1, 1, 1]),
    "captured-catch": ("function f(){try{throw {x:40}}catch(e){return ()=>e.x+2}} f()()",
                       "number:42", -1, [1, 1, 1]),
    "captured-tdz": ("function f(){let g=()=>x; try{g()}catch(e){return e instanceof ReferenceError}let x=0} f()",
                     "Boolean(true)", -1, [1, 1, 1]),
    "captured-const": ("function f(){const x=10;return ()=>x=9}try{f()()}catch(e){e instanceof TypeError}",
                       "Boolean(true)", -1, [1, 1, 1]),
    "catch-return": ("var hits=0;function f(){try{throw 40}catch(e){return e+2}finally{hits++}}f()",
                     "number:42", 1, [1, 1]),
    "outer-finally": ("var hits=0;function f(){try{try{return 40}catch(e){}}finally{hits+=2}} f()+hits",
                      "number:42", 2, [1, 1]),
    "nested-finally": ("var hits=0;function f(){try{return 40}finally{try {hits++}finally{hits++}}}f()+hits",
                       "number:42", 2, [1, 1]),
    "inner-catch": ("var hits=0;function f(){try{throw 40}finally{hits++;try{throw 1}catch(e){hits+=e}}}"
                    "try{f()}catch(e){e+hits}", "number:42", 2, [1, 1]),
    "return-overrides": ("function f(){try{throw 1}finally{return 42}} f()", "number:42", -1, [1, 1]),
    "throw-overrides": ("function f(){try{return 1}finally{throw 42}}try{f()}catch(e){e}",
                        "number:42", -1, [1, 1]),
    "loop-unwind": ("var hits=0;for(let i=0;i<3;i++){try{if(i===0)continue;break}finally{hits+=21}}hits",
                    "number:42", 42, [1]),
    "continue-zero": ("function f(i){while(i<42){try{i++;continue}finally{}}return i}f(40)",
                      "number:42", -1, [1, 1]),
    "break-overrides": ("function f(){a:try{return 1}finally{break a}return 42} f()",
                        "number:42", -1, [1, 1]),
    "cross-frame": ("var hits=0;function inner(){throw new TypeError('test')}"
                    "function outer(){try{inner()}finally{hits++}}"
                    "try{outer()}catch(e){if(e instanceof TypeError)hits+=41} hits",
                    "number:42", 42, [1, 1, 1]),
    "resume-ic": ("var o={x:0};for(let i=0;i<3;i++){try{throw 1}catch(e){o.x=o.x+e}finally{o.x=o.x+13}}o.x",
                  "number:42", -1, [1]),
    "uncaught-finally": ("var hits=0;function inner(){\nthrow new TypeError('bad')}\n"
                         "function outer(){try{inner()}finally{hits++;try{throw 1}catch(e){hits++}}} outer()",
                         "TypeError:2:1", 2, [1, 1, 1]),
}

# Check settled effects after the engine drains jobs. Native entry counts
# include the first activation of each body, never a continuation.
RESUMPTION = {
    "for-of": ("var hits=0;for(const n of [10,11,21])hits+=n;hits", "number:42", 42, [1]),
    "for-of-close": ("var hits=0;const it={[Symbol.iterator](){return this},"
                     "next(){return {value:40}},return(){hits+=2;return {}}};"
                     "for(const x of it){hits+=x;break}hits", "number:42", 42, [1, 1, 1, 1]),
    "for-of-abrupt": ("var hits=0;function* g(){try{yield 40}finally{hits+=2;throw 99}}"
                      "try{for(const x of g())throw x}catch(e){hits+=e}hits",
                      "number:42", 42, [1, 1]),
    "iterator-rest": ("let [x,,...tail]=[40,99,2];x+tail[0]", "number:42", -1, [1]),
    "lazy-generator": ("var hits=0;function* g(a=++hits){hits++;yield a}g();hits",
                       "number:1", 1, [1, 0]),
    "yield-next": ("function* g(x=20,...rest){const n=yield x;return n+rest[0]}"
                   "const it=g(undefined,2);it.next().value+it.next(20).value",
                   "number:42", -1, [1, 1]),
    "yield-throw": ("function* g(){try{yield 1}catch(e){yield e+2}}"
                    "let it=g();it.next();it.throw(40).value", "number:42", -1, [1, 1]),
    "yield-finally": ("var hits=0;function* g(){try{yield 0}finally{hits++;yield 9;hits++}}"
                      "let it=g();it.next();it.return(40);it.next().value+hits",
                      "number:42", 2, [1, 1]),
    "yield-delegate": ("function* a(){let n=yield 20;return n+1}"
                       "function* b(){return (yield* a())+1}let it=b();"
                       "it.next().value+it.next(20).value", "number:42", -1, [1, 1, 1]),
    "yield-ic": ("var hits=0;function* g(o){for(let i=0;i<3;i++)yield o.x}"
                 "for(let x of g({x:14}))hits+=x;hits", "number:42", 42, [1, 1]),
    "escaped-generator": ("var hits=0;function make(x){return function*(){"
                          "try{return x+(yield 42)}finally{hits++}}}var it=make(40)();it.next().value",
                          "number:42", 1, [1, 1, 1]),
    "escaped-await": ("var hits=0,release;async function f(){let o={x:40};"
                      "const n=await new Promise(r=>release=r);hits=o.x+n}f();42",
                      "number:42", 42, [1, 1, 1]),
    "yield-params": ("var hits=0;function* g([a]){hits++;yield a}"
                     "try{g(null)}catch(e){if(e instanceof TypeError)hits+=42}hits",
                     "number:42", 42, [1, 0]),
    "async-close-throw": ("var hits=0;async function* g(){try{yield 40}finally{await 0;throw 99}}"
                          "async function f(){try{for await(let x of g())throw x}"
                          "catch(e){hits=e+2}}f();42", "number:42", 42, [1, 1, 1]),
    "await-order": ("var hits=0;async function f(){hits=1;await 0;hits=hits*2}"
                    "f();hits+=20;hits", "number:21", 42, [1, 1]),
    "await-cells": ("var hits=0;async function f(){let x=39;let inc=()=>++x;"
                    "await 0;inc();await 0;hits=inc()+1}f();42", "number:42", 42, [1, 1, 2]),
    "await-ic": ("var hits=0;async function f(o){for(let i=0;i<3;i++){await 0;hits+=o.x}}"
                 "f({x:14});42", "number:42", 42, [1, 1]),
    "await-reject": ("var hits=0;async function f(){try{await Promise.reject(40)}"
                     "catch(e){hits=e}finally{await 0;hits+=2}}f();42", "number:42", 42, [1, 1]),
    "await-finally": ("var hits=0;async function f(){try{return 40}finally{await 0;hits+=2}}"
                      "f().then(v=>hits+=v);42", "number:42", 42, [1, 1, 1]),
    "await-close": ("var hits=0;async function* g(){try{yield 40;yield 99}finally{await 0;hits+=2}}"
                    "async function f(){for await(let x of g()){hits+=x;break}}f();42",
                    "number:42", 42, [1, 1, 1]),
    "async-ticks": ("var hits=0,ticks=0;async function run(){"
                    "for await(let x of [Promise.resolve(2)])hits=ticks*20+x}"
                    "Promise.resolve().then(()=>ticks++).then(()=>ticks++).then(()=>ticks++);run();42",
                    "number:42", 42, [1, 1, 1, 1, 1]),
    "async-close-reject": ("var hits=0;function* g(){try{yield Promise.reject(40)}finally{hits+=2}}"
                           "async function run(){try{for await(let x of g())hits=99}catch(e){hits+=e}}"
                           "run();42", "number:42", 42, [1, 1, 1]),
    "async-from-sync": ("var hits=0;async function f(){for await(let x of [Promise.resolve(40),2])"
                        "hits+=x}f();42", "number:42", 42, [1, 1]),
    "async-delegate": ("var hits=0;async function* g(){yield 1;await 0;yield* [20,21]}"
                       "async function f(){for await(const v of g())hits+=v}f();42",
                       "number:42", 42, [1, 1, 1]),
    "async-queue": ("var hits=0;async function* g(){yield await 40;return Promise.resolve(2)}"
                    "let it=g();it.next().then(r=>hits=r.value);it.next().then(r=>hits+=r.value);42",
                    "number:42", 42, [1, 1, 1, 1]),
}

CLASSES = {
    "new-target": (
        "function F(x){if(new.target){this.x=x}else return x} var o=new F(40);o.x+F(2)",
        "number:42", -1, [1, 2]),
    "arrow-target": (
        "function F(){this.f=()=>new.target} new F().f()===F",
        "Boolean(true)", -1, [1, 1, 1]),
    "derived-target": (
        "class A{constructor(){this.T=new.target}}class B extends A{}new B().T===B",
        "Boolean(true)", -1, [1, 1, 1]),
    "prototype-once": (
        "var hits=0;class A{}class B extends A{}function T(){}const P=new Proxy(T,{get(t,k){"
        "if(k==='prototype')hits++;return t[k]}});let o=Reflect.construct(B,[],P);"
        "o instanceof T&&hits===1",
        "Boolean(true)", 1, [1, 1, 1, 0, 1]),
    "derived-return": (
        "class A{}class B extends A{constructor(){return {x:42}}}new B().x",
        "number:42", -1, [1, 0, 1]),
    "derived-primitive": (
        "class A{}class B extends A{constructor(){super();return 4}}try{new B()}catch(e){"
        "e instanceof TypeError}",
        "Boolean(true)", -1, [1, 1, 1]),
    "call-class": (
        "var hits=0;class A{constructor(){hits++}}try{A()}catch(e){e instanceof TypeError&&hits===0}",
        "Boolean(true)", 0, [1, 0]),
    "before-super": (
        "class A{}class B extends A{constructor(){this.x=1;super()}}try{new B()}catch(e){"
        "e instanceof ReferenceError}",
        "Boolean(true)", -1, [1, 0, 1]),
    "twice-super": (
        "var hits=0;class A{constructor(){hits++}}class B extends A{x=hits+=10;constructor(){"
        "super();super()}}try{new B()}catch(e){e instanceof ReferenceError&&hits===12}",
        "Boolean(true)", 12, [1, 2, 1, 1]),
    "fields-order": (
        "var hits=0;class A{x=++hits;constructor(){hits=hits*10+2}}class B extends A{y=++hits;"
        "constructor(){super();hits=hits*10+4}}let b=new B();b.x===1&&b.y===13&&hits===134",
        "Boolean(true)", 134, [1, 1, 1, 1, 1]),
    "computed-keys": (
        "var hits=0;class A{[++hits]=20;static [++hits]=2} new A()[1]+new A()[1]+A[2]",
        "number:42", 2, [1, 2, 2, 1]),
    "static-block": (
        "class A{static x=20}class B extends A{static #y=2;static {this.x=super.x*2+this.#y}}B.x",
        "number:42", -1, [1, 0, 1, 0, 1, 1]),
    "super-method": (
        "class A{read(){return this.x}}class B extends A{x=40;read(){return super.read()+2}}"
        "new B().read()",
        "number:42", -1, [1, 1, 1, 1, 1, 1, 1, 1]),
    "super-accessors": (
        "class A{get value(){return this.x}set value(v){this.x=v}}class B extends A{run(){"
        "super.value=40;return super.value+2}}new B().run()",
        "number:42", -1, [1, 1, 1, 1, 1, 1, 1, 1]),
    "private-fields": (
        "class A{#x=40;get value(){return this.#x}set value(v){this.#x=v}}let a=new A();a.value+=2;"
        "a.value",
        "number:42", -1, [1, 1, 1, 1, 2, 1]),
    "private-method": (
        "class A{#x=40;#add(n){return this.#x+n} read(){return this.#add(2)}}new A().read()",
        "number:42", -1, [1, 1, 1, 1, 1, 1]),
    "private-accessors": (
        "class A{#x=40;get #v(){return this.#x}set #v(x){this.#x=x}run(){this.#v+=2;return this.#v}}"
        "new A().run()",
        "number:42", -1, [1, 1, 1, 1, 2, 1, 1]),
    "private-static": (
        "class A{static #x=40;static #add(n){return this.#x+n}static read(){return A.#add(2)}}"
        "A.read()",
        "number:42", -1, [1, 0, 1, 1, 1]),
    "private-test": (
        "class A{#x=1;static has(o){return #x in o}}A.has(new A())&&!A.has({})",
        "Boolean(true)", -1, [1, 1, 1, 1, 2]),
    "private-wrong-receiver": (
        "class C{#x=40;read(){return this.#x}}let c=new C();try{c.read.call({})}catch(e){"
        "if(e instanceof TypeError)c.read()+2}",
        "number:42", -1, [1, 1, 1, 1, 2]),
    "brand-isolation": (
        "function make(n){return class {static #x=n;static read(){return this.#x}}}let A=make(40),"
        "B=make(2);B.borrow=A.read;try{B.borrow()}catch(e){"
        "if(e instanceof TypeError)A.read()+B.read()}",
        "number:42", -1, [1, 2, 0, 2, 3]),
    "private-arrow": (
        "class A{#x=40;read(){return n=>this.#x+n}}let f=new A().read();f(2)",
        "number:42", -1, [1, 1, 1, 1, 1, 1]),
    "new-spread": (
        "class A{constructor(a,b){this.n=a+b}}new A(...[40,2]).n",
        "number:42", -1, [1, 1]),
    "super-spread": (
        "class A{constructor(a,b){this.n=a+b}}class B extends A{constructor(...args){super(...args)}"
        "}new B(...[40,2]).n",
        "number:42", -1, [1, 1, 1]),
    "spread-call": (
        "function f(a,b){return a+b}f(...[40,2])",
        "number:42", -1, [1, 1]),
    "spread-method": (
        "class A{x=40;add(n){return this.x+n}}new A().add(...[2])",
        "number:42", -1, [1, 1, 1, 1, 1]),
    "spread-iterator": (
        "var hits=0;function* g(){hits++;yield 40;hits++;yield 2}function add(a,b){return a+b}"
        "add(...g())",
        "number:42", 2, [1, 1, 1]),
    "bound-new": (
        "function A(a,b){this.x=a+b}let B=A.bind(null,40);let b=new B(2);b instanceof A&&b.x===42",
        "Boolean(true)", -1, [1, 1]),
    "proxy-new": (
        "var hits=0;class A{constructor(){hits++}}const P=new Proxy(A,{construct(t,args,n){hits+=2;"
        "return {x:args[0]}}});new P(40).x+hits",
        "number:42", 2, [1, 0, 1]),
    "class-ic": (
        "class A{constructor(x){this.x=x}read(){return this.x}}const a=new A(14);var sum=0;"
        "for(let i=0;i<3;i++)sum+=a.read();sum",
        "number:42", -1, [1, 1, 1, 3]),
    "class-throw": (
        "var hits=0;class A{constructor(){try{throw 40}finally{hits+=2}}}try{new A()}catch(e){e+hits}",
        "number:42", 2, [1, 1]),
    "class-yield": (
        "class A{#x=40;*g(){yield this.#x;yield 2}}let sum=0;for(let n of new A().g())sum+=n;sum",
        "number:42", -1, [1, 1, 1, 1, 1]),
    "class-await": (
        "var hits=0;class A{#x=40;async read(){await 0;hits=this.#x+2}}new A().read();42",
        "number:42", 42, [1, 1, 1, 1, 1]),
    "private-static-accessor": (
        "class A{static #x=40;static get #v(){return this.#x}static set #v(x){this.#x=x}"
        "static run(){this.#v+=2;return this.#v}}A.run()",
        "number:42", -1, [1, 0, 1, 2, 1, 1]),
    "extends-builtin": (
        "class A extends Array{read(){return this[0]+this[1]}}new A(40,2).read()",
        "number:42", -1, [1, 1, 1, 1]),
    "super-throw": (
        "var hits=0;class A{constructor(){hits++;throw 41}}class B extends A{x=hits+=10}try{new B()}"
        "catch(e){e+hits}",
        "number:42", 1, [1, 1, 1, 0]),
    "escaped-instance": (
        "function make(x){return class {#read(){return x}read(){return this.#read()+2}}}"
        "var saved=new (make(40))();saved.read()",
        "number:42", -1, [1, 1, 1, 1, 1, 1]),
    "bad-heritage": (
        "try{class A extends 1{}}catch(e){e instanceof TypeError}",
        "Boolean(true)", -1, [1, 0]),
    "super-arrow": (
        "class A{constructor(x){this.x=x}}class B extends A{#y=2;constructor(){"
        "let f=()=>super(40);f()}read(){return this.x+this.#y}}new B().read()",
        "number:42", -1, [1, 1, 1, 1, 1, 1, 1]),
    "super-retry": (
        "var hits=0;class A{constructor(){if(!hits++)throw 1}}class B extends A{"
        "x=40;constructor(){try{super()}catch{super()}}}new B().x+hits",
        "number:42", 2, [1, 2, 1, 1]),
    "initializer-throw": (
        "var hits=0;function fail(){hits++;throw 41}class A{x=fail();constructor(){hits+=10}}"
        "try{new A()}catch(e){e+hits}",
        "number:42", 1, [1, 1, 0, 1]),
    "derived-field-throw": (
        "var hits=0;class A{}class B extends A{x=fail();constructor(){try{super()}catch(e){"
        "hits+=e}}}function fail(){hits++;throw 41}new B();hits",
        "number:42", 42, [1, 1, 1, 1, 1]),
    "super-proxy": (
        "var hits=0;class A{}let P=new Proxy(A,{construct(){hits++;return {x:40}}});"
        "class B extends P{#y=2;read(){return this.x+this.#y}}B.prototype.read.call(new B())",
        "number:42", 1, [1, 0, 1, 1, 1, 1, 1]),
    "uncaught-constructor": (
        "class C{constructor(){\nthrow new TypeError('bad')}}new C()",
        "TypeError:2:1", -1, [1, 1]),
}

LITERALS = {
    "array-literal-segments": (
        'var hits=0;function build(){return [hits++,'
        + '[42,true,null,"\\ud800"],' * 300 +
        'hits++]}let a=build(),b=build();a[17][0]=0;'
        'a.length===302&&a[0]===0&&b[0]===2&&b[301]===3&&a[17]!==b[17]'
        '&&b[17][0]===42&&a[1][1]&&b[2][2]===null&&a[300][3].charCodeAt(0)===55296',
        "Boolean(true)", 4, [1, 2]),
    "regex-long-capture": (
        'let s="x".repeat(65536);let r=/(x+)(y?)/.exec(s);'
        'r[1]===s&&r[2]===""&&/abc()?/.exec("abc")[1]===undefined',
        "Boolean(true)", -1, [1]),
    "regex-replace-limit": (
        'let ok=false;try{"x".repeat(65536).replace(/(.+)/g,"$1".repeat(1024))}'
        'catch(e){ok=e instanceof RangeError}ok', "Boolean(true)", -1, [1]),
    "string-raw-absent": (
        'let ok=false;try{String.raw()}catch(e){ok=e instanceof TypeError}ok',
        "Boolean(true)", -1, [1]),
    "regex-fresh": (
        "function re(){return /a/g}let a=re(),b=re();"
        "a.test('a')&&a.lastIndex===1&&b.lastIndex===0&&a!==b",
        "Boolean(true)", -1, [1, 2]),
    "regex-named": (
        "/(?<\\u{1D453}>4)\\k<\\ud835\\udc53>/d.exec(\"44\").indices.groups.𝑓[1]+41",
        "number:42", -1, [1]),
    "regex-reentrant": (
        "var hits=0;let out=\"aa\".replace(/a/g,()=>{hits++;return \"x\"});out===\"xx\"&&hits===2",
        "Boolean(true)", 2, [1, 2]),
    "regex-unicode": (
        "let r=/a:😀/gu; r.test(\"a:😀\")&&r.lastIndex===4",
        "Boolean(true)", -1, [1]),
    "template-utf16": (
        r'function tag(a,x){return a[0]==="\ud800"&&a[1]==="\udc00"&&a.raw[0]==="\\ud800"&&x==="🐸"}'
        r'tag`\ud800${"🐸"}\u{dc00}`&&`\ud800${""}\udc00`==="\ud800\udc00"'
        r'&&eval("String.raw`"+"\ud800"+"`")==="\ud800"',
        "Boolean(true)", -1, [1, 1]),
    "template-identity": (
        "function tag(a){return a}function f(){return tag`x`}let a=f();"
        "a===f()&&a!==tag`x`&&Object.isFrozen(a)&&Object.isFrozen(a.raw)",
        "Boolean(true)", -1, [1, 3, 2]),
    "template-raw": (
        "function tag(a,n){return a[0]===undefined&&a.raw[0]==='\\\\u{}'&&a[1]==='!'&&n===42}tag`\\u{}${"
        "42}!`",
        "Boolean(true)", -1, [1, 1]),
    "template-receiver": (
        "let o={n:40,tag(parts,n){return this.n+n}};o.tag`a${2}b`",
        "number:42", -1, [1, 1]),
}

SCOPES = {
    "tail-transfer": (
        "'use strict';function run(n,x){return n===0?x:run(n-1,x+1)}run(5000,0)",
        "number:5000", -1, [1, 5001]),
    "tail-eval-rebound": (
        "function f(n){'use strict';if(!n)return 42;return eval(n-1)}eval=f;f(3000)",
        "number:42", -1, [1, 3001]),
    "half-conversions": (
        "const a=new Float16Array([65520,32767,-0,2**-24]);"
        "const v=new DataView(a.buffer);v.setFloat16(2,32767,true);"
        "a[0]===Infinity&&a[1]===32768&&Object.is(a[2],-0)&&v.getFloat16(6,true)===2**-24"
        "&&Math.f16round(32767)===a[1]&&new Uint8Array([Infinity])[0]===0",
        "Boolean(true)", -1, [1]),
    "source-span": (
        "let f=(x) /*a*/ => x + 1; String(f)==='(x) /*a*/ => x + 1'",
        "Boolean(true)", -1, [1, 0]),
    "host-null-checks": (
        "function check(v){return v==null && null==v && undefined==v && !v && (v??1)===v"
        " && typeof v==='undefined' && v!==undefined && v!==null}"
        "var hits=0;for(let i=0;i<300;i++)if(check($262.IsHTMLDDA))hits++;hits",
        "number:300", 300, [1, 300]),
    "sloppy-block-copy": (
        "function f(t){if(t){const x=g();function g(){return 42;}if(x!==42)throw x;}"
        "return g} f(false)===undefined && f(true)()===42",
        "Boolean(true)", -1, [1, 2, 2]),
    "legacy-regexp": (
        r"let r=/old/g;r.compile(/\400/i);r.test(' 0') && /\1(a)/.test('a') && /[\c1]/.test('\x11')",
        "Boolean(true)", -1, [1]),
    "length-coercion": (
        "var hits=0;let a=[1,2,3];a.length={valueOf(){hits++;return 1}};a.length",
        "number:1", 2, [1, 2]),
    "eval-with-order": (
        "with({x:1}){(function(){let x=40;with({}){(eval)('x+=2')}return x})()}",
        "number:42", -1, [1, 1]),
    "eval-arrow-target": (
        "function Probe(){return (()=>eval('new.target'))()}new Probe()===Probe",
        "Boolean(true)", -1, [1, 1, 1]),
    "local-slots": (
        "function swap(a,b){let t=a;a=b;b=t;return b.n+a}swap({n:40},2)",
        "number:42", -1, [1, 1]),
    "eval-live-binding": (
        "try{throw 40}catch(e){let n=1;eval('function get(){return e+n}');n++}get()",
        "number:42", -1, [1]),
    "eval-local": (
        "function f(x){eval(\"x+=2\");return x}f(40)",
        "number:42", -1, [1, 1]),
    "eval-capture": (
        "function make(x){return ()=>eval(\"x+=2\")}make(40)()",
        "number:42", -1, [1, 1, 1]),
    "eval-shadow": (
        "function f(x){{let x=2;eval(\"x++\")}return eval(\"x+2\")}f(40)",
        "number:42", -1, [1, 1]),
    "eval-spread": (
        "function f(x){return eval(...[\"x+2\"])}f(40)",
        "number:42", -1, [1, 1]),
    "eval-rebound": (
        "function f(eval){return eval(40)}f(n=>n+2)",
        "number:42", -1, [1, 1, 1]),
    "eval-strict": (
        "function f(){var x=40;eval(\"'use strict';var x=1\");return x+2}f()",
        "number:42", -1, [1, 1]),
    "eval-sloppy": (
        "function f(){eval(\"var x=40\");return x+2}f()",
        "number:42", -1, [1, 1]),
    "eval-catch": (
        "try{throw 40}catch(e){eval(\"e+2\")}",
        "number:42", -1, [1]),
    "eval-syntax": (
        "try{eval(\"var !\")}catch(e){e instanceof SyntaxError}",
        "Boolean(true)", -1, [1]),
    "eval-private": (
        "class C{#x=40;read(){return eval(\"this.#x+2\")}}new C().read()",
        "number:42", -1, [1, 1, 1, 1, 1]),
    "with-receiver": (
        "let o={x:40,f(){return this.x+2}};with(o){f()}",
        "number:42", -1, [1, 1]),
    "with-unscopables": (
        "let x=2,o={x:40,[Symbol.unscopables]:{x:true}};with(o){x+o.x}",
        "number:42", -1, [1]),
    "with-delete": (
        "var o={x:1};with(o){delete x}typeof o.x==='undefined'",
        "Boolean(true)", -1, [1]),
    "with-capture": (
        "var f;with({x:40}){f=()=>x+2}f()",
        "number:42", -1, [1, 1]),
    "eval-delete": (
        "eval(\"var removable=1\");delete removable&&typeof removable===\"undefined\"",
        "Boolean(true)", -1, [1]),
}

RESOURCES = {
    "using-order": (
        "var hits=0;{using a={[Symbol.dispose](){hits+=2}};using b={[Symbol.dispose](){hits=40}}}hits",
        "number:42", 42, [1, 1, 1]),
    "using-return": (
        "var hits=0;function f(){using x={[Symbol.dispose](){hits++}};return 40}f()+hits+1",
        "number:42", 1, [1, 1, 1]),
    "using-break": (
        "var hits=0;for(let x of [40,2,1]){using r={[Symbol.dispose](){hits+=x}};if(x===2)break}hits",
        "number:42", 42, [1, 2]),
    "using-throw": (
        "try{using r={[Symbol.dispose](){throw 2}};throw 40}catch(e){e.error+e.suppressed}",
        "number:42", -1, [1, 1]),
    "using-null": (
        "var hits=0;{using r=null;hits=42}hits",
        "number:42", 42, [1]),
    "using-invalid": (
        "try{using r=1}catch(e){e instanceof TypeError}",
        "Boolean(true)", -1, [1]),
    "using-yield": (
        "var hits=0;function* g(){using r={[Symbol.dispose](){hits+=2}};yield 40}let it=g();"
        "let x=it.next().value;it.return();x+hits",
        "number:42", 2, [1, 1, 1]),
    "using-async": (
        "var hits=0;async function f(){await using r={[Symbol.asyncDispose](){hits+=2}};return 40}"
        "f().then(n=>hits+=n);42",
        "number:42", 42, [1, 1, 1, 1]),
    "using-async-order": (
        "var hits=0;async function f(){await using a={[Symbol.dispose](){hits+=2}};await using b={"
        "async [Symbol.asyncDispose](){await 0;hits=40}}}f();42",
        "number:42", 42, [1, 1, 1, 1]),
    "using-async-error": (
        "var hits=0;async function f(){await using r={[Symbol.asyncDispose](){return Promise.reject(2)}"
        "};throw 40}f().catch(e=>hits=e.error+e.suppressed);42",
        "number:42", 42, [1, 1, 1, 1]),
}

# load hits, store hits, dense hits (subset), misses, fills
OPTIMIZED = {
    "opt-new": (
        "function Point(x,y){this.x=x;this.y=y}let a=[];"
        "for(let i=0;i<640;i++)a.push(new Point(i,2));a[40].x+a[0].y",
        "number:42", -1, [1, 640]),
    "opt-new-apply": (
        "function C(){this.init.apply(this,arguments)}"
        "C.prototype.init=function init(x,y){if(!x)x=40;this.x=x;this.y=y?y:2};"
        "let a=[];for(let i=0;i<640;i++)a.push(new C(i,0));a[0].x+a[139].y",
        "number:42", -1, [1, 640, 640]),
    "perf-mask": ("function f(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}"
                  "f([1,2,3,15],8)", "number:42", -1, [1, 1]),
    "perf-down": ("function f(a,n){let s=0;for(let i=n-1;i>=0;i--)s+=a[i^1];return s}"
                  "f([1,2,3,36],4)", "number:42", -1, [1, 1]),
    "perf-global": ("var hits=0;globalThis.probe=40;function read(){return probe}"
                    "let a=read();Object.defineProperty(globalThis,'probe',{get(){hits++;return 2}});"
                    "a+read()", "number:42", 1, [1, 2, 1]),
    "perf-regexp": ("let r=/(a)b/g;r.test('xab')&&r.lastIndex===3&&RegExp.$1==='a'"
                    "&&!r.test('xab')&&r.lastIndex===0?42:0", "number:42", -1, [1]),
    "tier-product": ("function f(a,b){let s=0;for(let i=0;i<7;i++)s+=a*b;return s}f(2,3)",
                     "number:42", -1, [1,1]),
    "tier-ssa": ("function f(a,b){return a*b+a*b}let s=0;for(let i=0;i<7;i++)s+=f(1,3);s",
                 "number:42", -1, [1,7]),
    "tier-fields": ("function f(a,b){let s=0;for(let i=0;i<12;i++){let o=i&1?a:b;s+=o.x}return s}"
                    "f({x:3},{y:1,x:4})", "number:42", -1, [1,1]),
    "tier-projection": ("function f(x){return ({a:x}).a+[x][0]}f(21)", "number:42", -1, [1,1]),
    "tier-escape": ("function f(x){return {a:x}}let a=f(40),b=f(2);a===b?0:a.a+b.a",
                    "number:42", -1, [1,2]),
    "tier-symbol": ("var d=Object.getOwnPropertyDescriptor(Symbol,'iterator');"
                    "d.value===Symbol.iterator&&!d.writable&&!d.configurable&&!d.enumerable"
                    "&&Symbol(undefined).description===undefined?42:0", "number:42", -1, [1]),
    "tier-deopt": ("function f(x){let s=0n;for(let i=0;i<42;i++)s+=x;return s}f(1n)",
                   "bigint:42", -1, [1,1]),
    "opt-elements": ("function f(a){let s=0;for(let i=0;i<4;i++)s+=a[i];return s}f([1,2,3,36])",
                     "number:42", -1, [1, 1]),
    "opt-hole": ("var hits=0,a=[1,2,,36];Object.defineProperty(Array.prototype,'2',"
                 "{get(){hits++;return 3},configurable:true});function f(a){let s=0;"
                 "for(let i=0;i<4;i++)s+=a[i];return s}let n=f(a);delete Array.prototype[2];n",
                 "number:42", 1, [1, 1, 1]),
    "opt-sum": ("function sum(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}sum(10)",
                "number:45", -1, [1, 1]),
    "opt-countdown": ("function sub(n){let s=100;for(let i=n;i>=1;i--)s-=i;return s}sub(10)",
                      "number:45", -1, [1, 1]),
    "opt-fields": ("function f(n){let a={x:12};for(let i=0;i<n;i++)a.x=a.x+3;return a.x}f(10)",
                   "number:42", -1, [1, 1]),
    "opt-inline": ("function scale(x){return x*2+1}function sum(n){let s=0;"
                   "for(let i=0;i<n;i++)s+=scale(i);return s}sum(10)", "number:100", -1, [1, 10, 1]),
    "opt-rebind": ("function add(x){return x+1}function sub(x){return x-1}let n=0;"
                   "for(let i=0;i<12;i++){if(i===8)add=sub;n=add(n)}n", "number:4", -1, [1, 8, 4]),
    "opt-captured": ("function f(n){let s=0;let read=()=>s;for(let i=0;i<n;i++)s+=i;"
                     "return read()}f(10)", "number:45", -1, [1, 1, 1]),
    "opt-widen": ("function f(){let s=0;for(let i=2147483645;i<=2147483647;i++)s+=i;"
                  "return s}f()", "number:6442450938", -1, [1, 1]),
    "opt-overflow": ("function f(){let s=2147483647;for(let i=0;i<4;i++)s=s+2;return s}f()",
                     "number:2147483655", -1, [1, 1]),
    "opt-bigint": ("function f(){let s=0n;for(let i=0;i<7;i++)s+=6n;return s}f()",
                   "bigint:42", -1, [1, 1]),
    "opt-zero": ("function f(){let s=-1;for(let i=0;i<5;i++)s*=0;return s}f()",
                 "number:-0", -1, [1, 1]),
}

CALL_SITES = {
    "site-numeric-builtin": (
        'var hits=0;function root(x){return Math.sqrt(x)}let o={root},t=0;'
        'for(let i=0;i<150;i++)t+=o.root(4);t+=o.root({valueOf(){hits++;return 9}});'
        'Math.sqrt=new Proxy(Math.sqrt,{apply(){hits++;return 8}});t+o.root(4)',
        "number:311", 2, [1, 152, 1, 1]),
    "site-nested-compact": (
        'var hits=0;function read(i){return this.data[i].n}function forward(i){return this.inner.read(i)}'
        'let item={n:1},o={forward,inner:{read,data:[item]}},t=0;'
        'for(let i=0;i<450;i++)t+=o.forward(0);Object.defineProperty(item,"n",{get(){hits++;return 9}});'
        't+o.forward(0)', "number:459", 1, [1, 451, 451, 1]),
    "site-compact": (
        'var hits=0;function read(i){return this.data[i].n}let item={n:1},o={read,data:[item]},t=0;'
        'for(let i=0;i<101;i++)t+=o.read(0);Object.defineProperty(item,"n",{get(){hits++;return 9}});'
        't+o.read(0)', "number:110", 1, [1, 102, 1]),
    "site-fixed": ("function add(a,b){return a+b}let n=0;for(let i=0;i<21;i++)n=add(n,2);n",
                   "number:42", -1, [1, 21]),
    "site-coercion": ("var hits=0;function add(a,b){return a+b}"
                      "let obj={valueOf(){hits++;return 13}},n=0;"
                      "for(let i=0;i<10;i++)n+=add(i===7?obj:1,2);n", "number:42", 1, [1, 10, 1]),
    "site-method": ("function get(){return this.x}let a={x:1,get},b={x:2,get},n=0;"
                    "for(let i=0;i<28;i++)n+=(i&1?a:b).get();n", "number:42", -1, [1, 28]),
    "site-closures": ("function make(x){return y=>x+y}let a=make(1),b=make(2),n=0;"
                      "for(let i=0;i<28;i++)n=(i&1?a:b)(n);n", "number:42", -1, [1, 2, 28]),
    "site-poly": ("function a(x){return x+1}function b(x){return x-1}let n=42;"
                  "for(let i=0;i<30;i++)n=(i&1?a:b)(n);n", "number:42", -1, [1, 15, 15]),
    "site-throw": ("var hits=0;function f(x){try{if(x===9)throw x;return x}finally{hits++}}"
                   "let n=0;for(let i=0;i<10;i++){try{n+=f(i)}catch(e){n+=e-3}}n",
                   "number:42", 10, [1, 10]),
    "site-rest": ("function sum(x,...xs){return x+xs[0]}let n=0;"
                  "for(let i=0;i<7;i++)n+=sum(2,4);n", "number:42", -1, [1, 7]),
    "site-arguments": ("function f(x){arguments[0]++;return x+arguments.length}let n=0;"
                       "for(let i=0;i<7;i++)n+=f(3,9);n", "number:42", -1, [1, 7]),
}

IC = {
    # The interpreted run primes the root -> x transition. Both native
    # modes reuse it for this.x even though the constructor runs only once.
    # read() and this.x each fill once and then hit twice. Replacing
    # a method can change its value without changing the prototype path.
    "class-ic": [4, 1, 0, 3, 2],
    "yield-ic": [2, 0, 0, 1, 1],
    "await-ic": [2, 0, 0, 1, 1],
    "resume-ic": [4, 4, 0, 5, 5],
    "named-ic": [1, 1, 0, 3, 3],
    "dense-ic": [1, 1, 2, 4, 4],
    "two-shapes": [2, 0, 0, 2, 2],
    "keys": [2, 0, 0, 2, 2],
    "allocation-loop": [3998, 0, 1999, 2, 2],
}
FIB = "function fib(n){if(n<2)return n;return fib(n-1)+fib(n-2)} "


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fib30", action="store_true", help="also run fib(30) in a release build")
    args = parser.parse_args()
    cases = {name: (*row, [1]) for name, row in CASES.items()}
    cases.update(CALLS)
    cases.update(CALL_SITES)
    cases.update(OPTIMIZED)
    cases.update(PROPERTIES)
    cases.update(UNWIND)
    cases.update(RESUMPTION)
    cases.update(CLASSES)
    cases.update(LITERALS)
    cases.update(SCOPES)
    cases.update(RESOURCES)
    cases["fib10"] = (FIB + "fib(10)", "number:55", -1, [1, 177])
    if args.fib30:
        cases["fib30"] = (FIB + "fib(30)", "number:832040", -1, [1, 2692537])
    subprocess.run(["cargo", "build", "--locked", "-p", "js-cli", "--features", "aot"], check=True)
    cli = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug/justscript"
    with tempfile.TemporaryDirectory() as tmp:
        for name, (source, expected, hits, entries) in cases.items():
            # Cargo tracks link arguments by name, so each object has a unique path.
            obj = Path(tmp).resolve() / f"{name}.o"
            (obj.parent / "case.js").write_text(source, encoding="utf-8")
            subprocess.run([cli, "--mode", "aot", "run", "case.js", "-o", obj],
                           cwd=tmp, check=True)
            build = subprocess.run([
                "cargo", "rustc", *(["--release"] if name == "fib30" else []), "--locked",
                "-p", "js-engine", "--features", "jit,aot",
                "--test", "modes", "--message-format=json-render-diagnostics", "--",
                "--cfg", "justscript_linked", "-C", f"link-arg={obj}",
            ], stdout=subprocess.PIPE, text=True, check=True)
            artifacts = (json.loads(line) for line in build.stdout.splitlines())
            binary, = [a["executable"] for a in artifacts if a.get("executable")
                       and a["target"]["name"] == "modes"]
            test = subprocess.run(
                [binary, "--exact", "linked_script_matches_both_vm_modes"],
                cwd=tmp, stdout=subprocess.PIPE, text=True, timeout=30,
                env=dict(os.environ, CASE_NAME=name, EXPECTED_RESULT=expected, EXPECTED_HITS=str(hits),
                         EXPECTED_ENTRIES=json.dumps(entries), EXPECTED_IC=json.dumps(IC.get(name))),
            )
            if test.returncode or "test result: ok. 1 passed" not in test.stdout:
                raise SystemExit(f"{name} failed or did not run\n{test.stdout}")
            ic = f", ic={IC[name]}" if name in IC else ""
            print(f"{name}: {expected}, hits={hits}, entries={entries}{ic}", flush=True)


if __name__ == "__main__":
    main()
