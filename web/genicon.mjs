// im-hub 品牌标识：一张消息卡（内含多条消息行）+ 第二个来源气泡叠在右上角，
// 用"多来源汇聚到一处"表达消息中枢。图形是本项目自己的标识；界面内功能图标走 lucide。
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
      <stop offset="0" stop-color="#FFFFFF" stop-opacity="0.22"/>
      <stop offset="0.6" stop-color="#FFFFFF" stop-opacity="0.03"/>
      <stop offset="1" stop-color="#FFFFFF" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <rect width="1024" height="1024" rx="228" fill="url(#g)"/>
  <rect width="1024" height="1024" rx="228" fill="url(#sheen)"/>

  <g transform="translate(512,512) scale(1.06) translate(-512,-468)">
  <rect x="168" y="312" width="470" height="392" rx="98" fill="#FFFFFF"/>
  <g fill="url(#g)" opacity="0.92">
    <rect x="248" y="392" width="312" height="40" rx="20"/>
    <rect x="248" y="466" width="312" height="40" rx="20"/>
    <rect x="248" y="540" width="196" height="40" rx="20"/>
  </g>
  <rect x="248" y="618" width="132" height="26" rx="13" fill="url(#g)" opacity="0.45"/>

  <rect x="588" y="216" width="268" height="228" rx="70" fill="url(#g)"/>
  <rect x="604" y="232" width="236" height="196" rx="58" fill="#FFFFFF"/>
  <g fill="url(#g)" opacity="0.9">
    <circle cx="670" cy="300" r="26"/>
    <circle cx="738" cy="300" r="26"/>
    <circle cx="722" cy="368" r="26"/>
  </g>
  </g>
</svg>`

function render(size) {
  return new Resvg(svg, { fitTo: { mode: 'width', value: size }, background: undefined }).render().asPng()
}

mkdirSync('public', { recursive: true })
mkdirSync('../crates/desktop/icons', { recursive: true })
mkdirSync('../docs/logo', { recursive: true })

// 仓库内的矢量源与位图（README / GitHub 页面直接显示）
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
