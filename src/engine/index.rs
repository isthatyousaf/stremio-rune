//! LocalSearch builds its searcher under the Core model's write lock. Use an
//! independent guest model on the IO pool, so a large feed cannot block a
//! frame or access a user's configured add-ons. Each query replaces the last.
use super::{Desktop, IO};
use futures::StreamExt;
use stremio_core::{
    Model,
    models::{common::Loadable, ctx::Ctx, local_search::LocalSearch},
    runtime::{
        Runtime, RuntimeAction,
        msg::{Action, ActionLoad, ActionSearch},
    },
    types::{
        content_settings::ContentSettingsBucket, events::DismissedEventsBucket,
        library::LibraryBucket, notifications::NotificationsBucket,
        search_history::SearchHistoryBucket, server_urls::ServerUrlsBucket,
        stream_presets::StreamPresetsBucket, streams::StreamsBucket,
    },
};
use tokio::sync::watch;

#[derive(Model, Clone)]
#[model(Desktop)]
struct Feed {
    ctx: Ctx,
    local: LocalSearch,
}

pub(crate) struct Index {
    pub query: watch::Sender<String>,
    pub results: watch::Receiver<(String, Vec<String>)>,
}

impl Index {
    pub fn start(wake: rune::Waker) -> Self {
        let (query, mut requests) = watch::channel(String::new());
        let (reply, results) = watch::channel((String::new(), vec![]));
        IO.spawn(async move {
            let ctx=Ctx::new(Default::default(),LibraryBucket::new(None,vec![]),StreamsBucket::new(None),
                ContentSettingsBucket::new(None),StreamPresetsBucket::new(None),ServerUrlsBucket::new::<Desktop>(None),
                NotificationsBucket::new::<Desktop>(None,vec![]),SearchHistoryBucket::new(None),DismissedEventsBucket::new(None));
            let (local,effects)=LocalSearch::new::<Desktop>();
            let (runtime,mut updates)=Runtime::<Desktop,Feed>::new(Feed{ctx,local},effects.into_iter().collect(),32);
            let dispatch=|action|runtime.dispatch(RuntimeAction{field:Some(FeedField::Local),action});
            dispatch(Action::Load(ActionLoad::LocalSearch));
            while updates.next().await.is_some(){
                let model=runtime.model().expect("local index");
                match &model.local.latest_records{
                    Some(Loadable::Ready(_))=>break,
                    Some(Loadable::Err(_))=>return,
                    _=>{}
                }
            }
            loop {
                tokio::select!{
                    Some(_)=updates.next()=>{},
                    changed=requests.changed()=>{
                        if changed.is_err(){break;}
                        let query=requests.borrow_and_update().clone();
                        if query.is_empty(){continue;}
                        dispatch(Action::Search(ActionSearch::Search{search_query:query.clone(),max_results:5}));
                        let mut names=Vec::new();
                        for item in &runtime.model().expect("local index").local.search_results{
                            if !names.contains(&item.name){names.push(item.name.clone());}
                        }
                        if reply.send((query,names)).is_err(){break;}
                        wake();
                    }
                }
            }
        });
        Self { query, results }
    }
}
