import http from 'node:http'
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const port = Number(process.argv[2] || 8765)
const outPath = resolve(process.argv[3] || join(here, '..', '..', 'profiles', 'vivo-x200s-collected.json'))
const page = readFileSync(join(here, 'collector.html'))

const server = http.createServer((req, res) => {
  if (req.method === 'GET' && (req.url === '/' || req.url.startsWith('/?'))) {
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
    res.end(page)
    return
  }
  if (req.method === 'POST' && req.url === '/collect') {
    const chunks = []
    req.on('data', (chunk) => chunks.push(chunk))
    req.on('end', () => {
      try {
        const body = Buffer.concat(chunks).toString('utf8')
        const data = JSON.parse(body)
        writeFileSync(outPath, JSON.stringify(data, null, 2))
        console.log(`saved ${body.length} bytes to ${outPath}`)
        res.writeHead(200, { 'Content-Type': 'application/json' })
        res.end(JSON.stringify({ ok: true, bytes: body.length }))
      } catch (error) {
        console.error('collect failed', error)
        res.writeHead(400, { 'Content-Type': 'application/json' })
        res.end(JSON.stringify({ ok: false, error: String(error) }))
      }
    })
    return
  }
  res.writeHead(404)
  res.end('not found')
})

server.listen(port, '127.0.0.1', () => {
  console.log(`collector listening http://127.0.0.1:${port} -> ${outPath}`)
})
