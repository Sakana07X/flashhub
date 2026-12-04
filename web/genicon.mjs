// im-hub 品牌标识：一个气泡里三条来自不同渠道的消息，只有一条是实的。
// 语义 = 多来源汇入一处，筛完只留重要的；形态只有一个容器 + 三条负形，16px 仍可辨。
// 界面内的功能图标一律用 lucide，不在这里画。
import { writeFileSync, mkdirSync } from 'node:fs'
import { Resvg } from '@resvg/resvg-js'
import pngToIco from 'png-to-ico'

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <radialGradient id="glow" cx="0.22" cy="0.12" r="0.95">
      <stop offset="0" stop-color="#7C6CFF" stop-opacity="0.22"/>
      <stop offset="1" stop-color="#7C6CFF" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="228" y1="244" x2="796" y2="772">
      <stop offset="0" stop-color="#9A86FF"/>
      <stop offset="0.5" stop-color="#5B8BF5"/>
      <stop offset="1" stop-color="#22D3EE"/>
    </linearGradient>
  </defs>

  <rect width="1024" height="1024" rx="228" fill="#14161F"/>
  <rect width="1024" height="1024" rx="228" fill="url(#glow)"/>

  <g fill="url(#g)">
    <rect x="228" y="244" width="568" height="528" rx="126"/>
    <path d="M300 706 L300 848 L428 734 Z"/>
  </g>

  <g fill="#FFFFFF">
    <rect x="312" y="348" width="400" height="76" rx="38" opacity="0.40"/>
    <rect x="312" y="450" width="332" height="76" rx="38" opacity="0.66"/>
    <rect x="312" y="552" width="262" height="76" rx="38"/>
  </g>
</svg>`

function render(size) {
  return new Resvg(svg, { fitTo: { mode: 'width', value: size }, background: undefined }).render().asPng()
}

mkdirSync('public', { recursive: true })
mkdirSync('../crates/desktop/icons', { recursive: true })
mkdirSync('../docs/logo', { recursive: true })
mkdirSync('.tmp', { recursive: true })

writeFileSync('../docs/logo/im-hub.svg', svg)
writeFileSync('../docs/logo/im-hub-1024.png', render(1024))
writeFileSync('../docs/logo/im-hub-512.png', render(512))

for (const [size, out] of Object.entries({ 512: 'public/icon-512.png', 192: 'public/icon-192.png', 180: 'public/apple-touch-icon.png' })) {
  writeFileSync(out, render(Number(size)))
}
writeFileSync('../crates/desktop/icons/icon.png', render(512))

const ico = await pngToIco(
  [256, 128, 64, 48, 32, 16].map((s) => {
    const p = `.tmp/imhub-${s}.png`
    writeFileSync(p, render(s))
    return p
  }),
)
writeFileSync('../crates/desktop/icons/icon.ico', ico)
console.log('identity rendered')
