# دليل بناء تطبيق سطح المكتب (لوحة تحكم لسان الحديثة) عبر Tauri

تم توليد هذا المشروع بالكامل من لغة البرمجة العربية **لسان (Lisan)**.

- **اسم التطبيق:** `لوحة تحكم لسان الحديثة`
- **معرّف الحزمة (Identifier):** `org.lisan.dashboard.desktop`
- **مجلد الواجهة:** `dist/index.html`

## خطوات التشغيل والبناء الأصلي (Linux / macOS / Windows)

```bash
# 1. تثبيت أداة Tauri CLI
npm install

# 2. تهيئة نواة Rust إن لم تكن موجودة وتشغيل وضع التطوير
npm run dev

# 3. بناء حزمة التثبيت النهائية (AppImage / deb / dmg / msi)
npm run build
```
