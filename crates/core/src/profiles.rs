//! 卡片模板（profile）：一套「怎么拆解一个问题」的配置。
//!
//! 核心机制（锚定 / 叠加 / 单层 / 回流）不在这里——这里只描述可替换的**范式**：
//! 轴叫什么、分几档、每档讲到哪停、卡片按哪些小节输出、用哪段系统提示词。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Card;

/// 一个档位。`stop` 是这一档的**停止条件**：讲到满足它为止，多讲就是噪音。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardLevel {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub stop: String,
}

/// 一套卡片模板。档位数量由用户决定（2–9 档都可以）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardProfile {
    /// 更新请求里可以不带 id（从路径取），所以给个默认值。
    #[serde(default)]
    pub id: String,
    pub label: String,
    /// 轴的名字：「理解深度」「你要拿它做什么」「参与层次」……
    #[serde(default)]
    pub axis_label: String,
    #[serde(default)]
    pub default_level: String,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// 卡片按这些小节输出（可为空 = 自由格式）
    #[serde(default)]
    pub sections: Vec<String>,
    pub levels: Vec<CardLevel>,
    #[serde(default)]
    pub system: String,
    /// 选中一段内容后，这张卡怎么称呼和执行「主动作」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<SelectionAction>,
    /// 卡片增强能力：只声明「要什么」，具体实现由 App 提供。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<CardCapabilities>,
}

/// 选中浮窗的语义。空字段由前端回退到「解释」。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionAction {
    #[serde(default)]
    pub action_label: String,
    #[serde(default)]
    pub default_prompt: String,
    #[serde(default)]
    pub ask_placeholder: String,
    #[serde(default)]
    pub followup_placeholder: String,
}

/// 一张卡可以挂载的能力。字段按能力 id 命名，模板只引用宿主已注册的实现。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<ReaderCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anki: Option<AnkiCapability>,
}

/// 双语阅读器。原文取卡片引文，译文/讲解取卡片首答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaderCapability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_lang: Option<String>,
}

/// AnkiConnect 制卡：模板只声明 deck / note type / 字段来源 / 标签。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnkiCapability {
    #[serde(default = "default_anki_deck")]
    pub deck: String,
    #[serde(default = "default_anki_note_type")]
    pub note_type: String,
    /// Anki 字段名 -> 卡片内容来源；留空时用 Front=quote、Back=answer。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, AnkiFieldSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnkiFieldSource {
    Quote,
    Question,
    Answer,
}

impl AnkiCapability {
    pub fn resolved_fields(&self) -> BTreeMap<String, AnkiFieldSource> {
        if self.fields.is_empty() {
            return BTreeMap::from([
                ("Front".to_string(), AnkiFieldSource::Quote),
                ("Back".to_string(), AnkiFieldSource::Answer),
            ]);
        }
        self.fields.clone()
    }
}

impl AnkiFieldSource {
    pub fn text<'a>(&self, card: &'a Card) -> &'a str {
        match self {
            AnkiFieldSource::Quote => &card.anchor.quote,
            AnkiFieldSource::Question => &card.question,
            AnkiFieldSource::Answer => &card.answer,
        }
    }
}

fn default_anki_deck() -> String {
    "StudyDeck".into()
}

fn default_anki_note_type() -> String {
    "Basic".into()
}

fn default_max_chars() -> usize {
    260
}

fn uuid_like() -> String {
    // 避免为一个小工具引入依赖：时间 + 进程内计数足够区分
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{nanos:09x}")
}

impl CardProfile {
    pub fn level(&self, id: &str) -> Option<&CardLevel> {
        self.levels.iter().find(|level| level.id == id)
    }

    /// 请求里带的档位优先；无效或缺失时退回模板默认档，
    /// 再退回**中间档**——三个真实模板的常用档都是中间那个，不是最浅的那个。
    pub fn resolved_level(&self, requested: Option<&str>) -> Option<&CardLevel> {
        if let Some(level) = requested.and_then(|id| self.level(id)) {
            return Some(level);
        }
        if let Some(level) = self.level(&self.default_level) {
            return Some(level);
        }
        if self.levels.is_empty() {
            return None;
        }
        Some(&self.levels[self.levels.len() / 2])
    }

    pub fn is_valid(&self) -> bool {
        !self.levels.is_empty() && self.levels.len() <= 9
    }

    /// 从 label 造一个稳定的 id（新建模板时用）。
    pub fn slug(label: &str) -> String {
        let mut out = String::new();
        for ch in label.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
            } else if ch.is_whitespace() || ch == '-' || ch == '_' || ch == '/' {
                if !out.ends_with('-') {
                    out.push('-');
                }
            }
        }
        let trimmed = out.trim_matches('-').to_string();
        if trimmed.is_empty() {
            // 纯中文等无法 ASCII 化的名字：给个短随机后缀，别让所有模板都叫 profile
            format!("p-{}", &uuid_like()[..6])
        } else {
            trimmed
        }
    }

    /// 内置：编程 / 技术（就是原来那套「能调 / 能改 / 能推」）。
    pub fn builtin_tech() -> Self {
        Self {
            id: "tech".into(),
            label: "编程 / 技术".into(),
            axis_label: "理解深度".into(),
            default_level: "can_tune".into(),
            max_chars: 260,
            // 「需要的理解深度」不列在这里：档位本身已经声明了深度，
            // 再让模型写一段就是同一件事说两遍。
            sections: vec![
                "一句话定义".into(),
                "在当前位置的角色".into(),
                "前置依赖（一层）".into(),
                "下一步".into(),
            ],
            levels: vec![
                CardLevel {
                    id: "can_use".into(),
                    label: "能调".into(),
                    stop: "读者只需要「会用」：一句话定义 + 它在当前方案里的角色 + 一个最小用法。不讲实现原理，不展开前置概念。".into(),
                },
                CardLevel {
                    id: "can_tune".into(),
                    label: "能改".into(),
                    stop: "读者需要「能改」：讲清关键参数、边界条件和常见误用，说明改动它牵动什么。不推导公式、不做证明。".into(),
                },
                CardLevel {
                    id: "can_derive".into(),
                    label: "能推".into(),
                    stop: "读者需要「能推」：给出核心机制的推导骨架，说明它为什么成立，并指出哪些前置概念必需。".into(),
                },
            ],
            system: "你是「卡片」：用户在主线对话里选中了一段文字，要就地展开解释。回答显示在一张浮层卡片里，不替换主线对话。".into(),
            selection: None,
            capabilities: None,
        }
    }

    /// 内置：翻译。原文是引文，首答是译文与取舍说明，并默认挂阅读器 + Anki。
    pub fn builtin_translation() -> Self {
        Self {
            id: "translation".into(),
            label: "翻译".into(),
            axis_label: "译文用途".into(),
            default_level: "natural".into(),
            max_chars: 380,
            sections: vec![
                "译文".into(),
                "关键表达".into(),
                "语域 / 取舍".into(),
                "下一步".into(),
            ],
            levels: vec![
                CardLevel {
                    id: "literal".into(),
                    label: "直译".into(),
                    stop: "优先保留原文结构：给准确译文，只解释必要的词义，不追求中文顺滑。".into(),
                },
                CardLevel {
                    id: "natural".into(),
                    label: "自然".into(),
                    stop: "译成自然、可读的中文：可以调整语序和搭配，但要保留原意与语气。".into(),
                },
                CardLevel {
                    id: "nuanced".into(),
                    label: "传神".into(),
                    stop: "在自然的基础上保留语域、双关、节奏和言外之意；说明做了哪些取舍。".into(),
                },
            ],
            system: "你是翻译卡片：把用户选中的原文译成中文，并按给定小节说明关键表达和取舍。回答显示在浮层卡片里，不替换主线对话。".into(),
            selection: Some(SelectionAction {
                action_label: "翻译".into(),
                default_prompt: "请翻译这段内容。".into(),
                ask_placeholder: "就这段内容问点什么…".into(),
                followup_placeholder: "继续追问这张翻译卡".into(),
            }),
            capabilities: Some(CardCapabilities {
                reader: Some(ReaderCapability {
                    source_lang: Some("en".into()),
                    target_lang: Some("zh-CN".into()),
                }),
                anki: Some(AnkiCapability {
                    deck: "StudyDeck".into(),
                    note_type: "Basic".into(),
                    fields: BTreeMap::new(),
                    tags: vec!["translation".into()],
                }),
            }),
        }
    }

    pub fn builtins() -> Vec<Self> {
        vec![Self::builtin_tech(), Self::builtin_translation()]
    }
}
