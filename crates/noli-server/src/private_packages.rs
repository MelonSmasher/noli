//! Private npm archives use native transport only. No third-party process sees a
//! bearer credential, controls redirects, buffers a download, or receives CA files.
use super::*;
use tokio_util::sync::CancellationToken;

pub(crate) struct PreparedPackageFetch<'a> {
    owner:&'a AuthorizedForgeClient,
    client:noli_forge::transport::ForgeClient,
    package:&'a str,
    version:&'a str,
}
impl AuthorizedForgeClient {
    pub(crate) async fn validate_private_package_fetch(&self,context:&ForgeCacheContext,package:&str,version:&str,artifact:bool,cancel:&CancellationToken)->Result<String> {
        noli_forge::distribution::validate_write(&ForgeDistributionWrite::FetchPackage {manager:ForgePackageManager::Npm,package:package.into(),version:version.into()})?;
        if self.cache_context(&context.repository).await?!=*context {return Err(revoked());}
        let registry=if artifact {
            if self.origin.provider!=ForgeKind::Gitlab {return Err(ForgeError::Unsupported("Artifact Registry requires a GitLab deployment.".into()));}
            self.origin.artifact_registry_base.clone().ok_or_else(||ForgeError::Unsupported("Configure the Artifact Registry npm URL in Accounts before fetching its private packages.".into()))?
        }else{match &context.repository.id {
            StableRepositoryId::Gitlab {project_id}=>format!("{}/projects/{project_id}/packages/npm",self.origin.rest_base.trim_end_matches('/')),
            StableRepositoryId::Github {..} if self.origin.web_base.trim_end_matches('/')=="https://github.com" && self.origin.rest_base.trim_end_matches('/')=="https://api.github.com"=>"https://npm.pkg.github.com".into(),
            _=>return Err(ForgeError::Unsupported("This deployment has no configured native npm registry endpoint.".into())),
        }};
        if !registry.starts_with("https://") || registry.contains(['\r','\n','@','\\']) {return Err(ForgeError::Input("Invalid native registry deployment.".into()));}
        if artifact {return Ok(registry);}
        if matches!(&context.repository.id,StableRepositoryId::Github {..}) {
            let (_,short)=package.split_once('/').ok_or_else(revoked)?;
            let mut found=false;
            for page in 1..=5 {
                let data=noli_forge::distribution::read(self,context,&ForgeDistributionRead::PackageVersions {kind:ForgePackageKind::Npm,name:short.into(),page},cancel).await?;
                let ForgeDistributionData::Items {items,next_page,..}=data else{return Err(revoked());};
                if items.iter().any(|item|item.name==version) {found=true;break;}
                if next_page.is_none() {break;}
            }
            if !found {return Err(ForgeError::NotFound("The exact npm version was not found in the bounded repository package catalog.".into()));}
            let resolved=noli_forge::origins::resolve_repository(self,noli_forge::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
            let scope=package.trim_start_matches('@').split('/').next().ok_or_else(revoked)?;
            if resolved.repository.path.split('/').next().is_none_or(|owner|!owner.eq_ignore_ascii_case(scope)) {return Err(ForgeError::PermissionDenied("The npm scope does not belong to the selected repository owner.".into()));}
        }else{
            noli_forge::distribution::read(self,context,&ForgeDistributionRead::Package {kind:ForgePackageKind::Npm,name:package.into(),version:version.into()},cancel).await?;
        }
        Ok(registry)
    }
    pub(crate) async fn prepare_private_package_fetch<'a>(&'a self,context:&ForgeCacheContext,package:&'a str,version:&'a str,artifact:bool,cancel:&CancellationToken)->Result<PreparedPackageFetch<'a>> {
        let mut registry=self.validate_private_package_fetch(context,package,version,artifact,cancel).await?;
        let credential=if artifact {
            let exchanged=noli_forge::artifact_registry::exchange(self,&self.account.user_id,cancel).await?;
            BearerCredential::new(exchanged.token())?
        }else{self.service.credential(self).await?.0};
        self.ensure_current().await?;
        // This private, non-persisted origin admits only the native configured
        // registry boundary. The acting account and pinned trust stay unchanged.
        let end=registry.trim_end_matches('/').len();registry.truncate(end);
        let origin=ForgeOrigin {id:self.origin.id.clone(),provider:self.origin.provider,web_base:self.origin.web_base.clone(),rest_base:registry,graphql_base:None,artifact_registry_base:None,ca_policy:self.origin.ca_policy.clone(),revision:self.origin.revision};
        let client=self.service.transport.client(origin,self.service.trust(&self.origin)?,ActorContext::Account {id:self.account.id.clone(),credential})?;
        Ok(PreparedPackageFetch {owner:self,client,package,version})
    }
}
impl PreparedPackageFetch<'_> {
    pub(crate) async fn download(self,file:tempfile::NamedTempFile,cancel:&CancellationToken)->Result<noli_forge::transport::download::PrivateTempFile> {
        noli_forge::registry_packages::fetch(&self,self.package,self.version,file,cancel).await
    }
}
impl ForgeRequester for PreparedPackageFetch<'_> {
    fn origin(&self)->&ForgeOrigin {self.client.origin()}
    async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse> {
        self.owner.ensure_current().await?;
        let response=tokio::select! {biased;
            _=cancel.cancelled()=>return Err(ForgeError::Cancelled("Native package fetch cancelled.".into())),
            _=self.owner.cancelled()=>return Err(revoked()),
            response=self.client.request(request,cancel)=>response,
        };
        self.owner.ensure_current().await?;
        response
    }
}
