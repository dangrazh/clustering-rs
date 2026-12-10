import { chromium,expect } from "@playwright/test";
import { mkdir } from "node:fs/promises";
await mkdir("target/ui-theme",{recursive:true});
const browser=await chromium.launch({headless:true});
const errors=[];
try {
  async function page(token,name){
    const mode=name==="Alice"?"light":"dark";const context=await browser.newContext({colorScheme:mode});
    if(!process.env.FIXTURE_EMAIL_LOGIN)await context.addCookies([{name:"app_session",value:token,url:process.env.FIXTURE_URL}]);
    const page=await context.newPage();page.on("pageerror",e=>errors.push(e.message));
    if(process.env.FIXTURE_EMAIL_LOGIN){
      await page.goto(`${process.env.FIXTURE_URL}/login`);
      await expect(page.locator('input')).toHaveCount(1);
      await page.screenshot({path:`target/ui-theme/login-${mode}.png`});
      const original=await page.locator("body").evaluate(e=>getComputedStyle(e).backgroundColor);await page.emulateMedia({colorScheme:mode==="light"?"dark":"light"});
      await expect.poll(()=>page.locator("body").evaluate(e=>getComputedStyle(e).backgroundColor)).not.toBe(original);await page.emulateMedia({colorScheme:mode});
      await page.getByLabel('Email',{exact:true}).fill(`${name.toLowerCase()}@example.invalid`);
      await page.getByRole('button',{name:'Sign in',exact:true}).click();
    }else await page.goto(process.env.FIXTURE_URL);
    await expect(page.locator("#signedInUser")).toHaveText(name);
    await expect(page.locator("#dashboard")).toBeVisible();
    await expect(page.locator("#dashboard .dashboard-panel")).toHaveCount(4);
    await expect(page.locator("#dashboard-all-title")).toBeVisible();
    await expect(page.locator("#dashboardGrid .dashboard-error").filter({hasText:"Unable"})).toHaveCount(0);
    await expect(page.locator("#dashboard .dashboard-panel").first()).toHaveCSS("background-color",await page.locator(".topbar").evaluate(e=>getComputedStyle(e).backgroundColor));
    await page.screenshot({path:`target/ui-theme/dashboard-${mode}.png`});
    await page.locator('[data-step="catalog"]').click();
    const library=page.locator(".dashboard-list[data-list=catalogAnalyses]");
    await expect(library.getByRole("button",{name:"Browser acceptance",exact:true})).toBeVisible();
    const panelColor=await page.locator(".topbar").evaluate(e=>getComputedStyle(e).backgroundColor);
    await expect(page.locator("#catalog .dashboard-panel").first()).toHaveCSS("background-color",panelColor);await expect(page.locator(".collaboration-bar")).toHaveCSS("background-color",panelColor);
    await page.screenshot({path:`target/ui-theme/library-${mode}.png`});
    await library.getByRole("button",{name:"Browser acceptance",exact:true}).click();
    await expect(page.locator("#sharedTitle")).toHaveText("Browser acceptance");
    await expect(page.locator("#clusterList .tree-row").first()).toBeVisible();
    await expect(page.locator("#detailTable table")).toBeVisible();
    const geometry=await page.evaluate(()=>Object.fromEntries(["results","clusterList","detailTable"].map(id=>{const r=document.getElementById(id).getBoundingClientRect();return [id,{width:r.width,height:r.height,x:r.x,y:r.y}]})));
    expect(geometry.detailTable.x).toBeGreaterThan(geometry.clusterList.x + geometry.clusterList.width);
    expect(geometry.detailTable.y).toBeLessThan(geometry.clusterList.y + 150);
    expect(geometry.clusterList.width).toBeGreaterThan(150);
    expect(geometry.detailTable.width).toBeGreaterThan(150);
    expect(geometry.detailTable.height).toBeGreaterThan(150);
    await expect(page.locator('#clusterList')).toContainText('Unclustered');
    await page.getByRole('searchbox',{name:'Filter cluster/theme labels'}).fill('NETWORK*CONNECTION');
    await expect(page.locator('#clusterList .theme-row')).toHaveCount(2);
    await page.getByRole('searchbox',{name:'Filter cluster/theme labels'}).fill('missing-label');
    await expect(page.locator('#clusterList')).toContainText('No clusters match');
    await page.getByRole('button',{name:'Clear all Filters',exact:true}).click();
    await expect(page.locator('#clusterList .tree-row')).toHaveCount(3);
    await page.setViewportSize({width:800,height:800});
    await expect(page.locator('#detailScrollTop')).toBeVisible();
    await page.locator('#detailScrollTop').evaluate(e=>e.scrollLeft=100);
    await expect.poll(()=>page.locator('#detailTable').evaluate(e=>e.scrollLeft)).toBeGreaterThan(0);
    await page.locator('#detailTable').evaluate(e=>e.scrollLeft=0);
    await expect.poll(()=>page.locator('#detailScrollTop').evaluate(e=>e.scrollLeft)).toBe(0);
    await page.setViewportSize({width:1280,height:900});
    await page.screenshot({path:`target/ui-theme/results-layout-${mode}.png`});
    return page;
  }
  const alice=await page(process.env.FIXTURE_ALICE,"Alice"),bob=await page(process.env.FIXTURE_BOB,"Bob");
  await alice.locator('#clusterList .tree-toggle').first().click();
  await alice.locator('[data-workflow-key="1:1"]').click();await alice.locator('#rowMenu [data-action="workflow"]').click();await alice.getByRole('button',{name:'Claim',exact:true}).click();
  await expect(alice.locator('#workflowPanel .reviewer-assignment')).toContainText('Theme reviewer');
  await expect.poll(()=>bob.evaluate(async()=>{const {state}=await import('/state.js');return state.shared.reviewers['1:1']?.value?.recorded?.name;})).toBe('Alice');
  await expect.poll(()=>bob.evaluate(async()=>{const {state}=await import('/state.js');return state.shared.reviewers['1']?.value?.userId;})).toBe(null);
  await alice.getByRole('button',{name:'Inherit cluster reviewer',exact:true}).click();await alice.locator('#closeWorkflow').click();
  for(const p of [alice,bob]){await p.locator('[data-workflow-key="1"]').click();await p.locator('#rowMenu [data-action="workflow"]').click();await p.locator("#editLabel").click();}
  await alice.locator('#labelForm input').fill("Alice's label");await bob.locator('#labelForm input').fill("Bob's retained draft");
  await alice.locator('#labelForm button').first().click();
  await expect(alice.locator("#workflowPanel .workflow-label")).toHaveText("Alice's label");
  await expect(bob.locator('#labelForm input')).toHaveValue("Bob's retained draft");
  await bob.locator('#labelForm button').first().click();await expect(bob.locator("#workflowError")).toContainText("changed");
  await bob.locator('#labelForm button').first().click();await bob.getByRole("dialog",{name:"Review conflicting change"}).getByRole("button",{name:"Submit draft"}).click();
  await expect(bob.locator("#workflowPanel .workflow-label")).toHaveText("Bob's retained draft");
  await alice.locator("#closeWorkflow").click();await alice.locator('[data-workflow-key="1"]').click();await alice.locator('#rowMenu [data-action="workflow"]').click();
  await expect(alice.locator("#workflowPanel .workflow-label")).toHaveText("Bob's retained draft");
  await alice.locator('#commentForm textarea').fill("Alice's comment");await alice.locator('#commentForm button').click();
  await expect(alice.locator("#commentList")).toContainText("Alice's comment");
  await bob.locator("#closeWorkflow").click();await bob.locator('[data-workflow-key="1"]').click();await bob.locator('#rowMenu [data-action="workflow"]').click();
  await expect(bob.locator("#commentList")).toContainText("Alice's comment");await expect(bob.locator("#commentList [data-edit]")).toHaveCount(0);
  await bob.getByRole("button",{name:"Claim",exact:true}).click();
  await expect(bob.locator("#workflowPanel select").first()).toHaveValue(await bob.evaluate(async()=>{const {state}=await import('/state.js');return state.user.id;}));
  await bob.locator("#closeWorkflow").click();
  // Wait for the save of this change; the status text can still show an earlier save.
  const pivotSaved=bob.waitForResponse(r=>r.url().endsWith("/view")&&r.request().method()==="POST"&&r.ok()&&r.request().postData().includes('"pivotRows":[2]'));
  await bob.evaluate(async()=>{const {state}=await import('/state.js');state.pivotRows=[2];});
  await pivotSaved;await expect(bob.locator("#personalSaveStatus")).toHaveText("View saved");
  await bob.reload();await bob.locator('[data-step="catalog"]').click();await bob.locator(".dashboard-list[data-list=catalogAnalyses]").getByRole("button",{name:"Browser acceptance",exact:true}).click();
  await expect.poll(()=>bob.evaluate(async()=>{const {state}=await import('/state.js');return state.pivotRows;})).toEqual([2]);
  await expect.poll(()=>alice.evaluate(async()=>{const {state}=await import('/state.js');return state.pivotRows;})).toEqual([]);
  // Each pivot drop sends one request; stacked drop listeners used to multiply them until the server answered "busy".
  await alice.locator("#closeWorkflow").click();await alice.locator('[data-step="pivot"]').click();
  for(const area of ["rows","columns"]){
    let sent=0;const count=r=>{if(r.url().endsWith("/pivot")&&r.method()==="POST")sent++;};alice.on("request",count);
    const done=alice.waitForResponse(r=>r.url().endsWith("/pivot")&&r.ok());
    await alice.locator(".pivot-field:not(.used):not([title=Number])").first().dragTo(alice.locator(`.pivot-drop-zone[data-pivot-area="${area}"]`));
    await done;await alice.waitForTimeout(300);alice.off("request",count);expect(sent).toBe(1);
  }
  await expect(alice.locator("#pivotTable table")).toBeVisible({timeout:30000});
  await alice.evaluate(async()=>{const {state}=await import('/state.js');state.pivotRows=[];state.pivotColumns=[];});
  await alice.locator('[data-step="results"]').click();await alice.locator('[data-workflow-key="1"]').click();await alice.locator('#rowMenu [data-action="workflow"]').click();
  await alice.locator("#commentForm textarea").fill("Retried once after lost acknowledgment");
  await alice.route("**/api/analyses/*/commands",async route=>{
    await route.fetch();await route.abort("failed");
  },{times:1});
  await alice.locator("#commentForm button").click();
  await expect(alice.locator("#commentList .comment-text").filter({hasText:"Retried once after lost acknowledgment"})).toHaveCount(1,{timeout:10000});
  // The first command commits, but its response is replaced with session expiry.
  // A different signed-in identity must not receive the retry or adopt the draft.
  let renewAsAlice=false;
  const originalIdentity=await alice.evaluate(async()=>{const {state}=await import('/state.js');return {user:state.user,csrf:state.csrf};});
  await alice.route("**/api/me",async route=>route.fulfill({json:renewAsAlice?originalIdentity:{user:{id:"another-user"},csrf:"wrong-user"}}));
  const renewalCommands=[];
  await alice.route("**/api/analyses/*/commands",async route=>{
    renewalCommands.push(route.request().postDataJSON().commandId);
    if(renewalCommands.length===1){await route.fetch();await route.fulfill({status:401,json:{error:"Session expired"}});}
    else await route.continue();
  });
  await alice.locator('#commentForm textarea').fill("Preserved through sign-in renewal");await alice.locator('#commentForm button').click();
  await expect(alice.locator("#sessionRenewal")).toContainText("different account");
  expect(renewalCommands.length).toBe(1);
  await alice.screenshot({path:"target/ui-theme/renewal-light.png"});
  renewAsAlice=true;
  await expect(alice.locator("#sessionRenewal")).toHaveCount(0);
  await expect(alice.locator("#commentList .comment-text").filter({hasText:"Preserved through sign-in renewal"})).toHaveCount(1);
  expect(renewalCommands.length).toBe(2);expect(renewalCommands[0]).toBe(renewalCommands[1]);
  await alice.unroute("**/api/me");await alice.unroute("**/api/analyses/*/commands");
  await alice.locator("#editLabel").click();await alice.locator("#labelForm input").fill("Keep during archive");
  const identity=await bob.evaluate(async()=>{const {state}=await import('/state.js');return {aid:state.analysisId,csrf:state.csrf,version:state.shared.analysis.version};});

  const archived=await bob.request.post(`${process.env.FIXTURE_URL}/api/analyses/${identity.aid}/commands`,{headers:{"X-CSRF-Token":identity.csrf},data:{commandId:crypto.randomUUID(),target:"",expected:identity.version,action:{type:"archive"}}});
  expect(archived.status()).toBe(200);const archiveState=await archived.json();
  for(const p of [alice,bob])await p.getByRole("dialog",{name:"Analysis update"}).getByRole("button",{name:"Close",exact:true}).click();
  await expect(alice.locator("#labelForm button").first()).toBeDisabled();await expect(alice.locator("#labelForm input")).toHaveValue("Keep during archive");
  const restored=await bob.request.post(`${process.env.FIXTURE_URL}/api/analyses/${identity.aid}/commands`,{headers:{"X-CSRF-Token":identity.csrf},data:{commandId:crypto.randomUUID(),target:"",expected:archiveState.snapshot.analysis.version,action:{type:"restore"}}});
  expect(restored.status()).toBe(200);await expect(alice.locator("#labelForm button").first()).toBeEnabled();
  const exported=await bob.request.post(`${process.env.FIXTURE_URL}/api/analyses/${identity.aid}/session/save`,{headers:{"X-CSRF-Token":identity.csrf},data:{}});expect(exported.status()).toBe(200);
  await alice.locator("#closeWorkflow").click();await alice.locator('[data-step="source"]').click();
  await alice.locator("#sessionInput").setInputFiles({name:"portable.icas",mimeType:"application/octet-stream",buffer:await exported.body()});
  await expect(alice.locator("#sharedTitle")).toContainText("Temporary analysis");
  await alice.locator("#centralSave").click();const saveDialog=alice.getByRole("dialog",{name:"Save analysis centrally"});await saveDialog.getByLabel("Analysis name").fill("Imported browser acceptance");await saveDialog.getByRole("button",{name:"Save",exact:true}).click();
  await expect(alice.locator("#sharedTitle")).toHaveText("Imported browser acceptance");
  await alice.locator('[data-workflow-key="1"]').click();await alice.locator('#rowMenu [data-action="workflow"]').click();await expect(alice.locator("#commentList [data-edit]")).toHaveCount(0);
  await expect(alice.locator("#workflowPanel")).toContainText("unconfirmed");
  for(const [p,mode] of [[alice,"light"],[bob,"dark"]]){
    if(await p.locator("#workflowDialog").isVisible())await p.locator("#closeWorkflow").click();
    await p.getByRole("button",{name:"My jobs",exact:true}).click();await expect(p.locator("#jobsDialog button").last()).toHaveText("Close");
    if(p===alice){
      await expect(p.locator("#jobsDialog .job-metadata").first()).toContainText("Source: browser-incidents.xlsx");
      const formatted = await p.evaluate(() => new Intl.NumberFormat().format(1200));
      await expect(p.locator("#jobsDialog .job-metadata").first()).toContainText(`Rows processed: ${formatted} of ${formatted}`);
      await expect(p.locator("#jobsDialog .job-metadata").first()).toContainText("Columns: 3");
    }
    await p.screenshot({path:`target/ui-theme/jobs-${mode}.png`});await p.locator("#jobsDialog").getByRole("button",{name:"Close",exact:true}).click();
  }

  // Reviewer filter, assigned-work navigation, cross-device settings and live removal.
  await bob.locator('[data-step="dashboard"]').click();
  const assigned=bob.locator('.dashboard-panel').filter({has:bob.locator('#dashboard-assigned-title')});
  await expect(assigned.locator('summary').first()).toContainText('Cluster 1');
  await assigned.locator('summary').first().click();
  await assigned.getByRole('button',{name:/^Cluster 1 —/}).click();
  await expect(bob.locator('#results')).toBeVisible();
  await expect(bob.locator('.tree-reviewer').first()).toHaveText('Bob');
  await bob.locator('.reviewer-filter summary').click();
  await bob.locator('.reviewer-choices').getByLabel('Unassigned',{exact:true}).check();
  await expect(bob.locator('[data-workflow-key="1"]')).toHaveCount(0);
  await expect.poll(()=>bob.evaluate(async()=>{const {state}=await import('/state.js');return state.reviewerFilter.unassigned;})).toBe(true);
  await bob.locator('[data-step="dashboard"]').click();
  await assigned.getByRole('button',{name:/^Theme 1:1 —/}).click();
  await expect(bob.locator('[data-workflow-key="1:1"]')).toBeVisible();
  await expect.poll(()=>bob.evaluate(async()=>{const {state}=await import('/state.js');return state.selection.type;})).toBe('theme');
  await bob.locator('[data-step="dashboard"]').click();
  await bob.getByRole('searchbox',{name:'Search All analyses'}).fill('Browser');
  await expect(bob.locator('#dashboardSave')).toHaveText('Dashboard settings saved');
  const otherDevice=await browser.newContext({colorScheme:'dark'});
  await otherDevice.addCookies([{name:'app_session',value:process.env.FIXTURE_BOB,url:process.env.FIXTURE_URL}]);
  const otherPage=await otherDevice.newPage();await otherPage.goto(process.env.FIXTURE_URL);
  await expect(otherPage.getByRole('searchbox',{name:'Search All analyses'})).toHaveValue('Browser');
  await otherPage.getByRole('searchbox',{name:'Search All analyses'}).fill('Separate device');
  await expect(otherPage.locator('#dashboardSave')).toHaveText('Dashboard settings saved');
  await expect(bob.getByRole('searchbox',{name:'Search All analyses'})).toHaveValue('Browser');
  await otherDevice.close();
  await bob.getByRole('searchbox',{name:'Search All analyses'}).fill('');
  await bob.getByRole('searchbox',{name:'Search All analyses'}).fill('Browser');
  await expect(bob.locator('#dashboardSave')).toHaveText('Dashboard settings saved');
  await bob.reload();
  await expect(bob.locator('#dashboard')).toBeVisible();
  await expect(bob.getByRole('searchbox',{name:'Search All analyses'})).toHaveValue('Browser');
  await expect(bob.locator('.dashboard-list details').first()).toHaveAttribute('open','');
  await bob.setViewportSize({width:700,height:950});
  await expect(bob.locator('.dashboard-grid')).toHaveCSS('grid-template-columns',/^[0-9.]+px$/);
  await bob.screenshot({path:'target/ui-theme/dashboard-narrow-dark.png',fullPage:true});
  await bob.setViewportSize({width:1280,height:900});
  await bob.screenshot({path:'target/ui-theme/dashboard-populated-dark.png',fullPage:true});
  const current=await bob.request.get(`${process.env.FIXTURE_URL}/api/analyses/${identity.aid}/review`);const snap=await current.json();
  const release=await bob.request.post(`${process.env.FIXTURE_URL}/api/analyses/${identity.aid}/commands`,{headers:{'X-CSRF-Token':identity.csrf},data:{commandId:crypto.randomUUID(),target:'1',expected:snap.reviewers['1'].version,action:{type:'reviewer',userId:null}}});
  expect(release.status()).toBe(200);
  await expect(bob.locator('.dashboard-list details')).toHaveCount(0);

  for(const [p,mode] of [[alice,"light"],[bob,"dark"]]){
    await p.locator('[data-step="dashboard"]').click();
    await expect(p.locator('#dashboard .dashboard-row').first()).toBeVisible();
    const rows=await p.locator('#dashboard .dashboard-row').evaluateAll(elements=>elements.map(row=>{
      const title=row.querySelector('button').getBoundingClientRect();
      const meta=row.querySelector('.dashboard-meta').getBoundingClientRect();
      return {overlap:Math.min(title.bottom,meta.bottom)-Math.max(title.top,meta.top),right:meta.left>=title.right};
    }));
    expect(rows.length).toBeGreaterThan(0);
    for(const row of rows){expect(row.overlap).toBeGreaterThan(0);expect(row.right).toBe(true);}
    await p.screenshot({path:`target/ui-theme/dashboard-single-line-${mode}.png`,fullPage:true});
  }
  if(errors.length)throw new Error(errors.join("\n"));
  console.log("PASS: two-browser edits, retained conflict draft, attribution, comment ownership, claiming, personal views, lost-ack retry, same-account sign-in renewal, archive/restore and portable import");
} finally {await browser.close();}
