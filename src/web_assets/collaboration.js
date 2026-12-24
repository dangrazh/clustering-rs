import { initializeSeries } from "./series.js";
import { initializeAdmin } from "./admin.js";
import { jobSummaryText } from "./jobs-view.js";
import { initializeDashboard } from "./dashboard.js";
import { initializeCatalog, closeDeletedAnalysis } from "./catalog.js";
import { state } from "./state.js";
import { request,fetchReview,fetchResult } from "./api.js";
import { loadResult,renderResults,reloadAfterRestructure } from "./results.js";
import { applyReviewResponse,renderSaveStatus,refreshWorkflow } from "./workflow.js";
import { captureView } from "./view-state.js";
import { listenForProgress } from "./analysis.js";
import { askDialog, noticeDialog } from "./ui.js";

async function json(url,options){const response=await request(url,options);const data=await response.json();if(!response.ok)throw Object.assign(new Error(data.error||response.statusText),{noAccess:response.status===403&&url==="api/me"});return data;}
const post=value=>({method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(value)});
let previousView="",viewBusy=false,saveCommand=null;
const viewId=crypto.randomUUID();
export async function initializeCollaboration(){
  const bar=document.createElement("section");bar.className="collaboration-bar";
  bar.innerHTML='<span id="signedInUser"></span> <button id="centralSave">Save centrally</button> <span id="sharedTitle"></span> <span id="personalSaveStatus"></span> <button id="signOut">Sign out</button>';
  document.querySelector("header").after(bar);
  document.getElementById("centralSave").onclick=async()=>{
    if(!state.jobId||state.analysisId)return;
    const name=await askDialog("Save analysis centrally","Choose a unique name for this shared analysis.",{value:saveCommand?.name||"",confirmLabel:"Save"});if(!name)return;
    if(!saveCommand||saveCommand.name!==name||saveCommand.jobId!==state.jobId)saveCommand={name,jobId:state.jobId,commandId:crypto.randomUUID(),view:captureView(state)};
    const button=document.getElementById("centralSave");button.disabled=true;
    document.querySelector("main").inert=true;
    try{const result=await json(`api/jobs/${state.jobId}/save-central`,post(saveCommand));await openAnalysis(result.id);saveCommand=null;}
    catch(e){noticeDialog(`Analysis was not confirmed saved: ${e.message}. Your temporary result remains available; retry with the same name.`);}
    finally{button.disabled=!!state.analysisId;document.querySelector("main").inert=false;}
  };
  document.getElementById("signOut").onclick=async()=>{await request("auth/logout",post({}));location.reload();};
  try{
    const session=await json("api/me");state.user=session.user;state.csrf=session.csrf;
    initializeAdmin(session.role || "User");
    document.getElementById("signedInUser").textContent=session.user.name;
    document.getElementById("signOut").hidden=!!session.signedInByProxy;
    state.users=await json("api/users");
  }catch(e){
    bar.replaceChildren();
    if(e.noAccess){bar.append(Object.assign(document.createElement("p"),{className:"workflow-error",textContent:e.message}));document.querySelector("main").inert=true;return;}
    const link=document.createElement("a");link.href="auth/login";link.textContent="Sign in";link.className="button primary";bar.append(link);
    document.querySelector("main").inert=true;return;
  }
  initializeSeries(openAnalysis);
  initializeCatalog(openAnalysis);
  initializeDashboard(openAnalysis).catch(error=>{document.getElementById("dashboardSave").textContent=`Dashboard unavailable: ${error.message}. Reload to retry.`;});
  let refreshing=false,refreshAgain=false;
  async function refreshShared(){
    if(refreshing){refreshAgain=true;return;}refreshing=true;
    try{
      do{refreshAgain=false;const aid=state.analysisId;if(!aid||state.loadingAnalysis)break;const snapshot=await fetchReview(state.jobId);
        if(aid!==state.analysisId)continue;
        const wasArchived=state.shared?.analysis.archived;applyReviewResponse(snapshot);renderResults(true);refreshWorkflow(()=>renderResults());
        if(snapshot.analysis.archived&&!wasArchived)noticeDialog("This analysis has been archived. Pending edits remain in the form for copying and cannot be saved until restoration.");
        renderSaveStatus();
      }while(refreshAgain);
    }finally{refreshing=false;}
  }
  // One change stream per tab. Each change goes to the panes as an "app-change" event and each
  // pane picks what concerns it; "dashboard-refresh" asks every pane to reload, because changes
  // may have been missed (on connecting, or when this tab fell behind).
  let retry=null;
  function connect(){
    const events=new EventSource("api/changes");
    events.onmessage=handleChange;
    events.onopen=()=>{window.dispatchEvent(new Event("dashboard-refresh"));refreshShared().catch(()=>{});};
    events.addEventListener("resync",()=>{window.dispatchEvent(new Event("dashboard-refresh"));refreshShared().catch(()=>{});});
    // The browser retries a lost connection by itself but gives up on an error response
    // (maintenance or an ended sign-in), so retry those here.
    events.onerror=()=>{window.dispatchEvent(new Event("live-disconnected"));if(events.readyState===EventSource.CLOSED&&!retry)retry=setTimeout(()=>{retry=null;connect();},5000);};
  }
  function handleChange(event){const data=JSON.parse(event.data);window.dispatchEvent(new CustomEvent("app-change",{detail:data}));if(data.resourceKind==="series"&&state.analysisId){refreshShared().catch(()=>{});return;}if(data.resourceKind!=="analysis")return;if(data.change?.kind==="deleteAnalysis"&&data.analysisId&&data.analysisId===state.analysisId){closeDeletedAnalysis(data.change.name);return;}if(data.change?.kind==="regenerateTitles"&&data.analysisId&&data.analysisId===state.analysisId){applyRegeneratedTitles(data.analysisId,data.change).catch(()=>{});return;}if(data.change?.kind==="restructure"&&data.analysisId&&data.analysisId===state.analysisId){applyRestructure(data.change).catch(()=>{});return;}if(data.analysisId&&data.analysisId===state.analysisId)refreshShared().catch(()=>{});}
  connect();
  window.addEventListener("shared-save-state",renderSaveStatus);
  const presence=document.createElement("span");presence.id="analysisPresence";bar.append(presence);
  const jobsButton=document.createElement("button");jobsButton.textContent="My jobs";bar.append(jobsButton);
  const jobsDialog=document.createElement("dialog");jobsDialog.id="jobsDialog";jobsDialog.className="app-dialog";jobsDialog.setAttribute("aria-labelledby","jobsTitle");document.body.append(jobsDialog);
  async function showJobs(){
    jobsDialog.replaceChildren();const title=document.createElement("h2");title.id="jobsTitle";title.textContent="My jobs";jobsDialog.append(title);
    for(const job of await json("api/jobs")){
      const row=document.createElement("p");row.className="job-row";const description=document.createElement("span");description.className="job-description";row.append(description);description.textContent=`${new Date(job.created).toLocaleString()} — ${job.state}${job.error?`: ${job.error}`:""} `;
      if(job.expires)description.append(`Available until ${new Date(job.expires*1000).toLocaleString()}. `);
      const details=document.createElement("span");details.className="job-metadata";
      details.textContent=jobSummaryText(job);
      description.append(details);
      const open=document.createElement("button");open.textContent=job.state==="finished"?"Open result":"View progress";row.append(open);
      open.disabled=["failed","cancelled"].includes(job.state);
      open.onclick=async()=>{if(job.metadata?.analysisId)await openAnalysis(job.metadata.analysisId);else{state.analysisId=null;state.jobId=job.id;if(job.state==="finished")await loadResult(job.id);else listenForProgress(job.id);}jobsDialog.close();};
      if(state.role!=="Read Only User"&&(["queued","running"].includes(job.state)||job.input&&["failed","cancelled"].includes(job.state))){
        const operation=["queued","running"].includes(job.state)?"cancel":"resubmit";
        const button=document.createElement("button");button.textContent=operation==="cancel"?"Cancel":"Resubmit";row.append(" ",button);
        button.onclick=async()=>{try{await json(`api/jobs/${job.id}/${operation}`,post({}));await showJobs();}catch(e){noticeDialog(e.message);}};
      }
      jobsDialog.append(row);
    }
    const actions=document.createElement("div");actions.className="dialog-actions";jobsDialog.append(actions);
    const refresh=document.createElement("button");refresh.textContent="Refresh";refresh.onclick=()=>showJobs().catch(e=>noticeDialog(e.message));actions.append(refresh);
    const close=document.createElement("button");close.textContent="Close";close.onclick=()=>jobsDialog.close();actions.append(close);
  }
  jobsButton.onclick=()=>{jobsDialog.showModal();showJobs().catch(e=>noticeDialog(e.message));};
  let presenceBusy=false;
  setInterval(async()=>{
    if(!state.analysisId||state.loadingAnalysis||presenceBusy){if(!state.analysisId)presence.textContent="";return;}
    presenceBusy=true;const aid=state.analysisId;
    try{const people=await json(`api/analyses/${aid}/presence`,post({viewId,cluster:state.presenceCluster||(state.selection?.cluster==null?null:String(state.selection.cluster))}));
      if(aid===state.analysisId)presence.textContent=people.map(p=>`${p.user.name}${p.cluster?` (cluster ${p.cluster})`:""}`).join(" · ");
    }catch{}finally{presenceBusy=false;}
  },2000);
  setInterval(async()=>{
    const central=!!state.analysisId;document.getElementById("centralSave").disabled=central||!state.analysis;
    document.getElementById("sharedTitle").textContent=state.shared?.analysis.name|| (state.analysis?"Temporary analysis — not centrally saved":"");
    if(!central||state.loadingAnalysis||viewBusy)return;
    const aid=state.analysisId,view=captureView(state),signature=JSON.stringify([aid,view]);if(signature===previousView)return;
    viewBusy=true;const status=document.getElementById("personalSaveStatus");status.textContent="Saving view…";
    try{await json(`api/analyses/${aid}/view`,post(view));previousView=signature;status.textContent="View saved";status.title="";}
    catch(error){status.textContent="View not saved — retrying";status.title=error.message;}finally{viewBusy=false;}
  },750);
}
// New generated titles replace the loaded ones in place, so nobody loses their pane, selection or filters.
// Titles people renamed are review data and keep taking precedence.
async function applyRegeneratedTitles(aid,change){
  const run=await fetchResult(aid);
  if(state.analysisId!==aid||!state.analysis)return;
  const fresh=new Map(run.clusters.map(c=>[c.id,c]));
  for(const cluster of state.analysis.clusters){
    const next=fresh.get(cluster.id);if(!next)continue;
    cluster.label=next.label;
    const themes=new Map(next.subgroups.map(t=>[t.id,t.label]));
    for(const theme of cluster.subgroups)if(themes.has(theme.id))theme.label=themes.get(theme.id);
  }
  renderResults(true);
  if(change.byId!==state.user?.id)await noticeDialog(`${change.by} regenerated the cluster and theme titles of this analysis. Renamed titles were kept.`);
}
// Someone else merged or created clusters: read the analysis again, keeping this person's view
// where the clusters still exist. Whoever made the change reloads on their own.
async function applyRestructure(change){
  if(change.byId===state.user?.id)return;
  await reloadAfterRestructure();
  const what=change.action==="mergeClusters"?"merged clusters into":"created";
  await noticeDialog(`${change.by} ${what} cluster C${String(change.cluster).padStart(4,"0")} in this analysis. The clusters were reloaded.`);
}
let openGeneration=0;
export async function openAnalysis(aid){
  state.guided=false;
  const generation=++openGeneration, previous={analysisId:state.analysisId,jobId:state.jobId};
  state.analysisId=aid;state.jobId=aid;state.saveStatus="Saved";
  try{const loaded=await loadResult(aid);if(loaded===false){if(generation===openGeneration&&state.jobId===aid)Object.assign(state,previous);return false;}if(generation===openGeneration)previousView=JSON.stringify([aid,captureView(state)]);return true;}
  catch(error){if(generation===openGeneration)Object.assign(state,previous);throw error;}
}
