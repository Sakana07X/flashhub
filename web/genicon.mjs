// im-hub 品牌标识：三条来自不同渠道的流，从左涌入同一个消息核心。
// 语义 = 多来源汇聚到一处（hub）；形态只由几条粗线和两个几何体构成，缩小到 32px 仍可辨。
// 界面内的功能图标一律用 lucide，不在这里画。
import { writeFileSync, mkdirSync } from 'node:fs'
import { Resvg } from '@resvg/resvg-js'
import pngToIco from 'png-to-ico'

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <linearGradient id="g" x1="0.12" y1="0" x2="0.88" y2="1">
      <stop offset="0" stop-color="#8B7CFF"/>
      <stop offset="0.52" stop-color="#5B8BF5"/>
      <stop offset="1" stop-color="#22D3EE"/>
    </linearGradient>
    <radialGradient id="sheen" cx="0.28" cy="0.12" r="0.85">
      <stop offset="0" stop-color="#FFFFFF" stop-opacity="0.20"/>
      <stop offset="0.6" stop-color="#FFFFFF" stop-opacity="0.03"/>
      <stop offset="1" stop-color="#FFFFFF" stop-opacity="0"/>
    </radialGradient>
  </defs>

  <rect width="1024" height="1024" rx="228" fill="url(#g)"/>
  <rect width="1024" height="1024" rx="228" fill="url(#sheen)"/>

  <g fill="none" stroke="#FFFFFF" stroke-width="58" stroke-linecap="round">
    <path d="M-40 224 C 220 224 450 330 620 386"/>
    <path d="M-40 512 H 596"/>
    <path d="M-40 800 C 220 800 450 694 620 638"/>
  </g>

  <circle cx="716" cy="512" r="186" fill="#FFFFFF"/>
  <g fill="url(#g)">
    <rect x="628" y="448" width="176" height="40" rx="20"/>
    <rect x="628" y="536" width="176" height="40" rx="20"/>
  </g>
</svg>`

function render(size) {
  return new Resvg(svg, { fitTo: { mode: 'width', value: size }, background: undefined }).render().asPng()
}

mkdirSync('public', { recursive: true })
mkdirSync('../crates/desktop/icons', { recursive: true })
mkdirSync('../docs/logo', { recursive: true })

writeFileSync('../docs/logo/im-hub.svg', svg)
writeFileSync('../docs/logo/im-hub-1024.png', render(1024))
writeFileSync('../docs/logo/im-hub-512.png', render(512))

for (const [size, out] of Object.entries({ 512: 'public/icon-512.png', 192: 'public/icon-192.png', 180: 'public/apple-touch-icon.png' })) {
  writeFileSync(out, render(Number(size)))
}
writeFileSync('../crates/desktop/icons/icon.png', render(512))

const ico = await pngToIco(
  [256, 128, 64, 48, 32, 16].map((s) => {
    const p = `${process.env.TEMP ?? '.'}/imhub-${s}.png`
    writeFileSync(p, render(s))
    return p
  }),
)
writeFileSync('../crates/desktop/icons/icon.ico', ico)
console.log('identity rendered')
