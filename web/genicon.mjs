// FlashHub 品牌标识：一束光柱从右上角穿入，三条断开的环套在柱身上。
// 源图由生图模型产出，落在 docs/logo/icon-source.png（1024 见方、圆角外透明），
// 本脚本只做尺寸派生与打包，不再手绘几何——保证仓库里图标和最终成图完全一致。
import { writeFileSync, mkdirSync, existsSync, readFileSync } from 'node:fs'
import { Resvg } from '@resvg/resvg-js'
import pngToIco from 'png-to-ico'

// 圆角半径：原图四角自带黑色三角底，取略小于它的半径把它整块裁掉，得到透明圆角（iOS 约 0.224×边长）
const RADIUS = 232
const SOURCE = '../docs/logo/icon-source.png'

function shell(b64, size, clip) {
  const r = (RADIUS * size) / 1024
  const mask = clip
    ? `<defs><clipPath id="card"><rect width="${size}" height="${size}" rx="${r}" ry="${r}"/></clipPath></defs><g clip-path="url(#card)">`
    : '<g>'
  return `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">
  ${mask}<image x="0" y="0" width="${size}" height="${size}" preserveAspectRatio="xMidYMid slice" xlink:href="data:image/png;base64,${b64}"/></g>
</svg>`
}

function render(svg, size) {
  return new Resvg(svg, { fitTo: { mode: 'width', value: size }, background: undefined }).render().asPng()
}

mkdirSync('public', { recursive: true })
mkdirSync('../crates/desktop/icons', { recursive: true })
mkdirSync('../docs/logo', { recursive: true })
mkdirSync('.tmp', { recursive: true })

// 首次运行：把原始成图裁成 1024 圆角透明版并入库；之后直接复用它
if (!existsSync(SOURCE)) {
  const raw = readFileSync('../.tmp/gen/icon-raw.png').toString('base64')
  writeFileSync(SOURCE, render(shell(raw, 1024, false), 1024))
  console.log('icon-source.png created from .tmp/gen/icon-raw.png')
}

const source = readFileSync(SOURCE).toString('base64')
const at = (size) => render(shell(source, size, true), size)

writeFileSync('../docs/logo/flashhub.svg', shell(at(256).toString('base64'), 256, false))
writeFileSync('../docs/logo/flashhub-1024.png', at(1024))
writeFileSync('../docs/logo/flashhub-512.png', at(512))

writeFileSync('public/icon-512.png', at(512))
writeFileSync('public/icon-192.png', at(192))
writeFileSync('public/apple-touch-icon.png', at(180))

writeFileSync('../crates/desktop/icons/icon.png', at(512))
const ico = await pngToIco(
  [256, 128, 64, 48, 32, 16].map((s) => {
    const p = `.tmp/flashhub-${s}.png`
    writeFileSync(p, at(s))
    return p
  }),
)
writeFileSync('../crates/desktop/icons/icon.ico', ico)

console.log('identity rendered from artwork')
