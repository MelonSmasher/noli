//! Repository-bound metadata lifecycle and native, resumable metadata reads.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMetadataScope {
    Repository,
    /// Must be the selected GitLab project's native namespace or an observed ancestor.
    GitlabGroup { group_id: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeLabelFields {
    pub name: String,
    /// Six hexadecimal digits, optionally prefixed with '#'; GitLab also accepts CSS names.
    pub color: String,
    pub description: String,
    /// GitLab project label priority. GitHub and group labels require None.
    pub priority: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeLabelSnapshot {
    pub scope: ForgeMetadataScope,
    pub id: String,
    pub fields: ForgeLabelFields,
    /// Captured when supplied by the deployment, to fence concurrent archival.
    pub archived: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMilestoneFields {
    pub title: String,
    pub description: String,
    /// ISO date for GitLab; ISO date or RFC3339 timestamp for GitHub.
    pub due_date: Option<String>,
    /// GitLab only.
    pub start_date: Option<String>,
    pub closed: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMilestoneSnapshot {
    pub scope: ForgeMetadataScope,
    pub id: String,
    /// GitHub number or GitLab iid. The global native ID remains authoritative.
    pub number: String,
    pub fields: ForgeMilestoneFields,
    pub updated_at: String,
    pub web_url: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIterationSnapshot {
    pub scope: ForgeMetadataScope,
    pub id: String,
    pub number: String,
    /// Automatically scheduled iterations may have no title or description.
    pub title: Option<String>,
    pub description: Option<String>,
    pub state: u32,
    pub start_date: Option<String>,
    pub due_date: Option<String>,
    pub updated_at: String,
    pub web_url: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMetadataMutation {
    CreateLabel { scope: ForgeMetadataScope, fields: ForgeLabelFields },
    EditLabel { expected: ForgeLabelSnapshot, fields: ForgeLabelFields },
    DeleteLabel { expected: ForgeLabelSnapshot, confirmed: bool },
    /// One copied source snapshot and one destination, never an unapproved bulk loop.
    CloneLabel {
        source_repository: crate::StableRepositoryId,
        source: ForgeLabelSnapshot,
        destination: ForgeMetadataScope,
        name: String,
        /// A forced overwrite needs the exact current destination, not a boolean.
        expected_destination: Option<ForgeLabelSnapshot>,
    },
    CreateMilestone { scope: ForgeMetadataScope, fields: ForgeMilestoneFields },
    EditMilestone { expected: ForgeMilestoneSnapshot, fields: ForgeMilestoneFields },
    DeleteMilestone { expected: ForgeMilestoneSnapshot, confirmed: bool },
}
fn positive(value: &str) -> bool { value.parse::<u64>().is_ok_and(|v| v > 0 && v.to_string() == value) }
fn name(value: &str) -> bool { !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control) }
fn scope(value: &ForgeMetadataScope) -> bool { match value { ForgeMetadataScope::Repository => true, ForgeMetadataScope::GitlabGroup {group_id} => positive(group_id) } }
fn label(value: &ForgeLabelFields) -> bool { name(&value.name) && forge_metadata_color(&value.color).is_some() && value.description.len() <= 1024 * 1024 }
fn milestone(value: &ForgeMilestoneFields) -> bool { name(&value.title) && value.description.len() <= 1024 * 1024 && value.due_date.as_ref().is_none_or(|v| v.len() <= 64 && due_instant(v).is_some()) && value.start_date.as_ref().is_none_or(|v| crate::valid_board_date(v)) }
impl ForgeMetadataMutation {
    pub fn destructive(&self) -> bool { matches!(self, Self::DeleteLabel {..} | Self::DeleteMilestone {..}) }
    pub fn validate(&self) -> Result<(), &'static str> {
        let valid = match self {
            Self::CreateLabel {scope:s,fields} => scope(s) && label(fields),
            Self::EditLabel {expected,fields} => scope(&expected.scope) && positive(&expected.id) && label(&expected.fields) && label(fields) && fields != &expected.fields,
            Self::DeleteLabel {expected,confirmed} => *confirmed && scope(&expected.scope) && positive(&expected.id) && label(&expected.fields),
            Self::CloneLabel {source_repository,source,destination,name:n,expected_destination} => positive(source_repository.provider_id()) && scope(&source.scope) && scope(destination) && positive(&source.id) && label(&source.fields) && name(n) && expected_destination.as_ref().is_none_or(|v| v.scope == *destination && positive(&v.id) && label(&v.fields) && v.fields.name == *n),
            Self::CreateMilestone {scope:s,fields} => scope(s) && milestone(fields),
            Self::EditMilestone {expected,fields} => scope(&expected.scope) && positive(&expected.id) && positive(&expected.number) && milestone(&expected.fields) && milestone(fields) && fields != &expected.fields,
            Self::DeleteMilestone {expected,confirmed} => *confirmed && scope(&expected.scope) && positive(&expected.id) && positive(&expected.number) && milestone(&expected.fields),
        };
        if valid { Ok(()) } else { Err("Metadata requires valid native identities, nonempty names, a changed value and explicit deletion confirmation.") }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMetadataRead {
    Labels { scope: ForgeMetadataScope, include_inherited: bool, page: u32 },
    /// Name is matched exactly within the chosen scope and optional ancestors.
    Label { scope: ForgeMetadataScope, name: String, include_inherited: bool },
    /// Resolve a source owner/repository or namespace/project path on this deployment.
    CloneRepository { path: String },
    /// Same deployment/account, read-only source discovery for per-label clone approval.
    CloneSources { source_repository: crate::StableRepositoryId, scope: ForgeMetadataScope, page: u32 },
    CloneSource { source_repository: crate::StableRepositoryId, scope: ForgeMetadataScope, name: String },
    Milestones { scope: ForgeMetadataScope, include_inherited: bool, state: ForgeMetadataState, page: u32 },
    /// GitHub milestone number; GitLab native milestone ID.
    Milestone { scope: ForgeMetadataScope, id: String },
    Iterations { scope: ForgeMetadataScope, include_inherited: bool, state: ForgeIterationState, page: u32 },
    Iteration { scope: ForgeMetadataScope, id: String, include_inherited: bool },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMetadataState { Open, Closed, All }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIterationState { Opened, Upcoming, Current, Closed, All }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMetadataPage<T> { pub items: Vec<T>, pub next_page: Option<u32>, pub truncated: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ForgeMetadataData {
    Labels(ForgeMetadataPage<ForgeLabelSnapshot>), Label(ForgeLabelSnapshot),
    Milestones(ForgeMetadataPage<ForgeMilestoneSnapshot>), Milestone(ForgeMilestoneSnapshot),
    Iterations(ForgeMetadataPage<ForgeIterationSnapshot>), Iteration(ForgeIterationSnapshot),
    CloneRepository(crate::ForgeRepository),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMetadataRequest { pub offline: bool, pub read: ForgeMetadataRead }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMetadataEvidence {
    Label { snapshot: ForgeLabelSnapshot },
    Milestone { snapshot: ForgeMilestoneSnapshot },
    DeletedLabel { snapshot: ForgeLabelSnapshot },
    DeletedMilestone { snapshot: ForgeMilestoneSnapshot },
}

fn same_label_fields(actual: &ForgeLabelFields, desired: &ForgeLabelFields) -> bool {
    actual.name == desired.name && actual.description == desired.description && actual.priority == desired.priority && forge_metadata_color(&actual.color).zip(forge_metadata_color(&desired.color)).is_some_and(|(a,b)| a.eq_ignore_ascii_case(b))
}
fn same_due(actual: &Option<String>, desired: &Option<String>) -> bool {
    actual == desired || actual.as_deref().zip(desired.as_deref()).and_then(|(a,b)| due_instant(a).zip(due_instant(b))).is_some_and(|(a,b)| a == b)
}
fn due_instant(value: &str) -> Option<jiff::Timestamp> {
    if value.len() == 10 && crate::valid_board_date(value) {
        return value.parse::<jiff::civil::Date>().ok()?.to_zoned(jiff::tz::TimeZone::UTC).ok().map(|date| date.timestamp());
    }
    value.parse::<jiff::Timestamp>().ok()
}
fn same_milestone_fields(actual: &ForgeMilestoneFields, desired: &ForgeMilestoneFields) -> bool {
    actual.title == desired.title && actual.description == desired.description && actual.closed == desired.closed && actual.start_date == desired.start_date && same_due(&actual.due_date,&desired.due_date)
}
impl ForgeMetadataEvidence {
    pub fn matches(&self, mutation: &ForgeMetadataMutation) -> bool {
        if mutation.validate().is_err() {return false;}
        match (self,mutation) {
            (Self::Label {snapshot},ForgeMetadataMutation::CreateLabel {scope,fields}) => positive(&snapshot.id) && snapshot.scope == *scope && snapshot.archived != Some(true) && same_label_fields(&snapshot.fields,fields),
            (Self::Label {snapshot},ForgeMetadataMutation::EditLabel {expected,fields}) => snapshot.scope == expected.scope && snapshot.id == expected.id && snapshot.archived == expected.archived && same_label_fields(&snapshot.fields,fields),
            (Self::Label {snapshot},ForgeMetadataMutation::CloneLabel {source_repository,source,destination,name,expected_destination}) => {
                let mut fields = source.fields.clone(); fields.name = name.clone();
                if source_repository.provider() == crate::ForgeKind::Github || matches!(destination,ForgeMetadataScope::GitlabGroup {..}) {fields.priority = None;}
                positive(&snapshot.id) && snapshot.scope == *destination && same_label_fields(&snapshot.fields,&fields) && match expected_destination {Some(expected)=>snapshot.id == expected.id && snapshot.archived == expected.archived,None=>snapshot.archived != Some(true)}
            },
            (Self::Milestone {snapshot},ForgeMetadataMutation::CreateMilestone {scope,fields}) => positive(&snapshot.id) && positive(&snapshot.number) && snapshot.scope == *scope && !snapshot.updated_at.is_empty() && same_milestone_fields(&snapshot.fields,fields),
            (Self::Milestone {snapshot},ForgeMetadataMutation::EditMilestone {expected,fields}) => snapshot.scope == expected.scope && snapshot.id == expected.id && snapshot.number == expected.number && !snapshot.updated_at.is_empty() && same_milestone_fields(&snapshot.fields,fields),
            (Self::DeletedLabel {snapshot},ForgeMetadataMutation::DeleteLabel {expected,..}) => snapshot == expected,
            (Self::DeletedMilestone {snapshot},ForgeMetadataMutation::DeleteMilestone {expected,..}) => snapshot == expected,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMetadataResponse {
    pub owner: crate::ForgeReadOwner,
    pub context: crate::ForgeCacheContext,
    pub snapshot: crate::ForgeCollectionSnapshot<ForgeMetadataData>,
}

/// CSS named colors are normalized before approval dispatch and reconciliation.
/// Hex input borrows the original bytes, with no table lookup or allocation.
pub fn forge_metadata_color(value: &str) -> Option<&str> {
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {return Some(hex);}
    const COLORS: &[(&str,&str)] = &[
        ("aliceblue","f0f8ff"),("antiquewhite","faebd7"),("aqua","00ffff"),("aquamarine","7fffd4"),("azure","f0ffff"),
        ("beige","f5f5dc"),("bisque","ffe4c4"),("black","000000"),("blanchedalmond","ffebcd"),("blue","0000ff"),("blueviolet","8a2be2"),("brown","a52a2a"),("burlywood","deb887"),
        ("cadetblue","5f9ea0"),("chartreuse","7fff00"),("chocolate","d2691e"),("coral","ff7f50"),("cornflowerblue","6495ed"),("cornsilk","fff8dc"),("crimson","dc143c"),("cyan","00ffff"),
        ("darkblue","00008b"),("darkcyan","008b8b"),("darkgoldenrod","b8860b"),("darkgray","a9a9a9"),("darkgrey","a9a9a9"),("darkgreen","006400"),("darkkhaki","bdb76b"),("darkmagenta","8b008b"),("darkolivegreen","556b2f"),("darkorange","ff8c00"),("darkorchid","9932cc"),("darkred","8b0000"),("darksalmon","e9967a"),("darkseagreen","8fbc8f"),("darkslateblue","483d8b"),("darkslategray","2f4f4f"),("darkslategrey","2f4f4f"),("darkturquoise","00ced1"),("darkviolet","9400d3"),
        ("deeppink","ff1493"),("deepskyblue","00bfff"),("dimgray","696969"),("dimgrey","696969"),("dodgerblue","1e90ff"),
        ("firebrick","b22222"),("floralwhite","fffaf0"),("forestgreen","228b22"),("fuchsia","ff00ff"),
        ("gainsboro","dcdcdc"),("ghostwhite","f8f8ff"),("gold","ffd700"),("goldenrod","daa520"),("gray","808080"),("grey","808080"),("green","008000"),("greenyellow","adff2f"),
        ("honeydew","f0fff0"),("hotpink","ff69b4"),("indianred","cd5c5c"),("indigo","4b0082"),("ivory","fffff0"),("khaki","f0e68c"),
        ("lavender","e6e6fa"),("lavenderblush","fff0f5"),("lawngreen","7cfc00"),("lemonchiffon","fffacd"),("lightblue","add8e6"),("lightcoral","f08080"),("lightcyan","e0ffff"),("lightgoldenrodyellow","fafad2"),("lightgray","d3d3d3"),("lightgrey","d3d3d3"),("lightgreen","90ee90"),("lightpink","ffb6c1"),("lightsalmon","ffa07a"),("lightseagreen","20b2aa"),("lightskyblue","87cefa"),("lightslategray","778899"),("lightslategrey","778899"),("lightsteelblue","b0c4de"),("lightyellow","ffffe0"),("lime","00ff00"),("limegreen","32cd32"),("linen","faf0e6"),
        ("magenta","ff00ff"),("maroon","800000"),("mediumaquamarine","66cdaa"),("mediumblue","0000cd"),("mediumorchid","ba55d3"),("mediumpurple","9370db"),("mediumseagreen","3cb371"),("mediumslateblue","7b68ee"),("mediumspringgreen","00fa9a"),("mediumturquoise","48d1cc"),("mediumvioletred","c71585"),("midnightblue","191970"),("mintcream","f5fffa"),("mistyrose","ffe4e1"),("moccasin","ffe4b5"),
        ("navajowhite","ffdead"),("navy","000080"),("oldlace","fdf5e6"),("olive","808000"),("olivedrab","6b8e23"),("orange","ffa500"),("orangered","ff4500"),("orchid","da70d6"),
        ("palegoldenrod","eee8aa"),("palegreen","98fb98"),("paleturquoise","afeeee"),("palevioletred","db7093"),("papayawhip","ffefd5"),("peachpuff","ffdab9"),("peru","cd853f"),("pink","ffc0cb"),("plum","dda0dd"),("powderblue","b0e0e6"),("purple","800080"),
        ("rebeccapurple","663399"),("red","ff0000"),("rosybrown","bc8f8f"),("royalblue","4169e1"),("saddlebrown","8b4513"),("salmon","fa8072"),("sandybrown","f4a460"),("seagreen","2e8b57"),("seashell","fff5ee"),("sienna","a0522d"),("silver","c0c0c0"),("skyblue","87ceeb"),("slateblue","6a5acd"),("slategray","708090"),("slategrey","708090"),("snow","fffafa"),("springgreen","00ff7f"),("steelblue","4682b4"),
        ("tan","d2b48c"),("teal","008080"),("thistle","d8bfd8"),("tomato","ff6347"),("turquoise","40e0d0"),("violet","ee82ee"),("wheat","f5deb3"),("white","ffffff"),("whitesmoke","f5f5f5"),("yellow","ffff00"),("yellowgreen","9acd32"),
    ];
    COLORS.iter().find(|(name,_)| name.eq_ignore_ascii_case(value)).map(|(_,hex)| *hex)
}
