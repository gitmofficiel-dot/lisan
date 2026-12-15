'use strict';

// اختبار دخاني شامل لتشغيل وتصحيح F5 / Ctrl+F5 داخل استوديو لسان المبني
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vscode = require('vscode');

const LOG_PATH = process.env.LISAN_SMOKE_LOG || '';

function log(msg) {
  const line = `[lisan-f5-smoke] ${msg}`;
  console.log(line);
  if (LOG_PATH) {
    fs.appendFileSync(LOG_PATH, line + '\n', 'utf8');
  }
}

async function waitFor(predicate, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const val = predicate();
    if (val) {
      return val;
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`انتهت المهلة بانتظار: ${label}`);
}

async function run() {
  const wsDir = process.env.LISAN_SMOKE_WS;
  assert.ok(wsDir && fs.existsSync(wsDir), 'متغير LISAN_SMOKE_WS يجب أن يشير إلى مجلد عمل صالح');

  log(`بدء الاختبار داخل المحرر: ${vscode.env.appName} (${vscode.env.appRoot})`);
  assert.ok(
    vscode.env.appName && vscode.env.appName.includes('Lisan Studio'),
    `اسم المحرر غير متوقع: ${vscode.env.appName}`
  );

  const filePath = path.join(wsDir, 'smoke.lsn');
  fs.writeFileSync(
    filePath,
    'دع س = 10\nدع ص = 20\nدع المجموع = س + ص\nاطبع(المجموع)\n',
    'utf8'
  );

  const fileUri = vscode.Uri.file(filePath);
  const doc = await vscode.workspace.openTextDocument(fileUri);
  let shown = false;
  for (let i = 0; i < 20; i++) {
    try {
      await vscode.window.showTextDocument(doc);
      shown = true;
      break;
    } catch (err) {
      if (i === 19) throw err;
      await new Promise((r) => setTimeout(r, 250));
    }
  }
  assert.ok(shown, 'تعذر فتح ملف لسان في المحرر');
  assert.strictEqual(doc.languageId, 'lisan', 'يجب التعرف على الملف بلغة lisan');

  // انتظار التفعيل التلقائي لإضافة لغة لسان عبر onLanguage:lisan
  const ext = vscode.extensions.getExtension('lisan-lang.lisan-arabic-lang');
  assert.ok(ext, 'إضافة lisan-lang.lisan-arabic-lang غير موجودة في المحرر المبني');
  await waitFor(() => ext.isActive, 10000, 'تفعيل إضافة لغة لسان تلقائياً');
  log('تم تفعيل إضافة لسان تلقائياً عند فتح ملف .lsn');

  let sessionEvents = [];
  let terminatedSessions = 0;

  const dTerm = vscode.debug.onDidTerminateDebugSession(() => {
    terminatedSessions += 1;
  });
  const dTracker = vscode.debug.registerDebugAdapterTrackerFactory('lisan', {
    createDebugAdapterTracker() {
      return {
        onDidSendMessage(msg) {
          sessionEvents.push(msg);
        },
      };
    },
  });

  try {
    // 1) F5 (تصحيح مع نقطة توقف + فحص المتغيرات + تقييم + خطوة + متابعة)
    log('1) اختبار F5 (workbench.action.debug.start) مع نقطة توقف على السطر 3...');
    sessionEvents = [];
    const prevTerm1 = terminatedSessions;
    const bp = new vscode.SourceBreakpoint(new vscode.Location(fileUri, new vscode.Position(2, 0)));
    vscode.debug.addBreakpoints([bp]);

    await vscode.commands.executeCommand('workbench.action.debug.start');

    const stoppedBp = await waitFor(
      () => sessionEvents.find((m) => m.type === 'event' && m.event === 'stopped'),
      10000,
      'توقف المصحح عند نقطة التوقف'
    );
    assert.strictEqual(stoppedBp.body.reason, 'breakpoint', 'سبب التوقف يجب أن يكون breakpoint');

    const active = await waitFor(() => vscode.debug.activeDebugSession, 5000, 'جلسة تصحيح نشطة');
    assert.strictEqual(active.type, 'lisan');

    const threads = await active.customRequest('threads');
    assert.ok(threads.threads && threads.threads.length === 1 && threads.threads[0].id === 1);

    const stack = await active.customRequest('stackTrace', { threadId: 1 });
    assert.strictEqual(stack.stackFrames[0].line, 3, 'يجب أن يتوقف المصحح عند السطر 3');

    const vars = await active.customRequest('variables', { variablesReference: 1 });
    const varMap = new Map(vars.variables.map((v) => [v.name, v.value]));
    assert.strictEqual(varMap.get('س'), '10');
    assert.strictEqual(varMap.get('ص'), '20');

    const evalRes = await active.customRequest('evaluate', { expression: 'س + ص', frameId: 1 });
    assert.strictEqual(evalRes.result, '30');

    // خطوة واحدة (next) من السطر 3 إلى السطر 4
    const stoppedCountBeforeStep = sessionEvents.filter((m) => m.type === 'event' && m.event === 'stopped').length;
    await active.customRequest('next', { threadId: 1 });
    await waitFor(
      () => sessionEvents.filter((m) => m.type === 'event' && m.event === 'stopped').length > stoppedCountBeforeStep,
      5000,
      'التوقف بعد خطوة next'
    );
    const stackAfterStep = await active.customRequest('stackTrace', { threadId: 1 });
    assert.strictEqual(stackAfterStep.stackFrames[0].line, 4, 'بعد next يجب الانتقال للسطر 4');

    // متابعة حتى الإنهاء والتحقق من المخرجات
    await active.customRequest('continue', { threadId: 1 });
    await waitFor(() => terminatedSessions > prevTerm1, 10000, 'إنهاء جلسة التصحيح الأولى');

    const out1 = sessionEvents
      .filter((m) => m.type === 'event' && m.event === 'output' && m.body && m.body.category === 'stdout')
      .map((m) => m.body.output)
      .join('');
    assert.strictEqual(out1.trim(), '30', `مخرجات الجلسة الأولى غير متوقعة: ${JSON.stringify(out1)}`);
    log('نجح اختبار F5 (نقطة التوقف + المتغيرات + التقييم + الخطوة + المتابعة + المخرجات = 30)');

    // 2) تعديل الملف دون حفظ ثم F5 للتحقق من الحفظ التلقائي قبل التشغيل
    log('2) اختبار الحفظ التلقائي عند F5 على ملف معدَّل غير محفوظ...');
    vscode.debug.removeBreakpoints([bp]);
    const edit = new vscode.WorkspaceEdit();
    edit.replace(fileUri, new vscode.Range(0, 0, 0, doc.lineAt(0).text.length), 'دع س = 100');
    const applied = await vscode.workspace.applyEdit(edit);
    assert.ok(applied && doc.isDirty, 'يجب أن يصبح الملف معدَّلاً (dirty) قبل الضغط على F5');

    sessionEvents = [];
    const prevTerm2 = terminatedSessions;
    await vscode.commands.executeCommand('workbench.action.debug.start');
    await waitFor(() => terminatedSessions > prevTerm2, 10000, 'إنهاء جلسة F5 بعد التعديل');
    assert.strictEqual(doc.isDirty, false, 'يجب حفظ الملف تلقائياً قبل بدء التصحيح');

    const out2 = sessionEvents
      .filter((m) => m.type === 'event' && m.event === 'output' && m.body && m.body.category === 'stdout')
      .map((m) => m.body.output)
      .join('');
    assert.strictEqual(out2.trim(), '120', `مخرجات الجلسة الثانية غير متوقعة: ${JSON.stringify(out2)}`);
    log('نجح اختبار الحفظ التلقائي عند F5 (المخرجات = 120)');

    // 3) Ctrl+F5 (تشغيل بدون تصحيح: يتجاهل نقاط التوقف ويكمل للنهاية)
    log('3) اختبار Ctrl+F5 (workbench.action.debug.run) مع وجود نقطة توقف...');
    const bp2 = new vscode.SourceBreakpoint(new vscode.Location(fileUri, new vscode.Position(2, 0)));
    vscode.debug.addBreakpoints([bp2]);

    sessionEvents = [];
    const prevTerm3 = terminatedSessions;
    await vscode.commands.executeCommand('workbench.action.debug.run');
    await waitFor(() => terminatedSessions > prevTerm3, 10000, 'إنهاء جلسة Ctrl+F5 بدون توقف');

    const stoppedInNoDebug = sessionEvents.filter((m) => m.type === 'event' && m.event === 'stopped');
    assert.strictEqual(stoppedInNoDebug.length, 0, 'وضع Ctrl+F5 (noDebug) لا يجب أن يتوقف عند نقاط التوقف');

    const out3 = sessionEvents
      .filter((m) => m.type === 'event' && m.event === 'output' && m.body && m.body.category === 'stdout')
      .map((m) => m.body.output)
      .join('');
    assert.strictEqual(out3.trim(), '120', `مخرجات Ctrl+F5 غير متوقعة: ${JSON.stringify(out3)}`);
    vscode.debug.removeBreakpoints([bp2]);
    log('نجح اختبار Ctrl+F5 (تجاوز نقاط التوقف والمخرجات = 120)');
    log('اكتملت جميع اختبارات F5 و Ctrl+F5 داخل استوديو لسان بنجاح.');
  } finally {
    dTerm.dispose();
    dTracker.dispose();
  }
}

module.exports = { run };
