use algebra::{element::ModuleBasisElement, module::Module};
use bivec::BiVec;
use enum_dispatch::enum_dispatch;
use ext::{CCC, chain_complex::FreeChainComplex};
use fp::vector::FpVector;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sseq::coordinates::{Bidegree, BidegreeElement, BidegreeGenerator};

use crate::{
    resolution_wrapper::Resolution,
    sseq::{ClassState, ProductItem, SseqWrapper},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub recipients: Vec<Recipient>,
    pub sseq: SseqChoice,
    pub action: Action,
}

impl std::fmt::Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} ({:?})", self.action.to_string(), self.sseq)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Recipient {
    Sseq,
    Resolver,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SseqChoice {
    Main,
    Unit,
}

/// This is just a list of everything that implements `ActionT`. We use this instead of `Box<dyn
/// ActionT>` so that Serde is happy.
#[enum_dispatch]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Action {
    // JS -> Sseq
    AddProductDifferential,
    AddProductType,
    AddPermanentClass,
    AddDifferential,
    SetClassName,
    Clear,
    BlockRefresh,

    // Resolver -> Sseq
    AddProduct,
    AddClass,

    // Resolver -> JS
    Resolving,
    Complete,

    // JS -> Resolver
    Construct,
    ConstructJson,
    Resolve,

    // Sseq -> JS
    SetStructline,
    SetDifferential,
    SetClass,
    SetPageList,

    // Queries
    QueryTable,
    QueryTableResult,
    QueryBoundaryString,
    QueryBoundaryStringResult,

    // Error
    Error,
}

/// The name `Action` is sort-of a misnomer. It is the content of any message that is sent between
/// the different objects. There are three functions to implement.
///
/// The function `user` really should be a trait constant, except that makes `enum_dispatch`
/// unhappy. It indicates whether this action comes from a user action. For example, `AddProduct`
/// is not a user action but `AddProductType` is. This field doesn't really make sense for messages
/// sent *to* the user, but we set it as false anyway (which is the default).
///
/// The functions `act_sseq` and `act_resolution` executes the action of the command on the
/// corresponding object. These are by default empty and should be left empty if the action is not
/// expected to act on the corresponding object. For example, `AddDifferential` has an empty
/// `act_resolution` function.
#[enum_dispatch(Action)]
#[allow(unused_variables)]
pub trait ActionT: std::fmt::Debug {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        unimplemented!();
    }
    fn act_resolution(&self, resolution: &mut Resolution<CCC>) -> Option<Message> {
        unimplemented!();
    }
    fn to_string(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddDifferential {
    pub b: Bidegree,
    pub r: i32,
    pub source: Vec<u32>,
    pub target: Vec<u32>,
}

impl ActionT for AddDifferential {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        let source = BidegreeElement::new(self.b, FpVector::from_slice(sseq.p, &self.source));
        let target_vec = FpVector::from_slice(sseq.p, &self.target);

        sseq.inner
            .add_differential(self.r, &source, target_vec.as_slice());
        sseq.add_differential_propagate(self.r, &source, 0);
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddProductType {
    pub b: Bidegree,
    pub class: Vec<u32>,
    pub name: String,
    pub permanent: bool,
}

impl ActionT for AddProductType {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        sseq.add_product_type(&self.name, self.b, true, self.permanent);
        None
    }

    fn act_resolution(&self, resolution: &mut Resolution<CCC>) -> Option<Message> {
        resolution.add_product(self.b, self.class.clone(), &self.name);
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddPermanentClass {
    pub b: Bidegree,
    pub class: Vec<u32>,
}

impl ActionT for AddPermanentClass {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        let class = BidegreeElement::new(self.b, FpVector::from_slice(sseq.p, &self.class));

        sseq.inner.add_permanent_class(&class);
        sseq.add_differential_propagate(i32::MAX, &class, 0);

        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetClassName {
    pub b: Bidegree,
    pub idx: usize,
    pub name: String,
}

impl ActionT for SetClassName {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        sseq.set_class_name(self.b, self.idx, self.name.clone());
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Clear {}
impl ActionT for Clear {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        sseq.clear();
        None
    }
}

/// This blocks the sseq object from recomputing classes and edges. This is useful when performing
/// a large number of operations in a row, e.g. when loading files or undoing.
///
/// When loading a new file, this is both sent to the SseqManager and the ResolutionManager. All
/// the ResolutionManager does is forward this request to the SseqManager. This is important, since
/// these two messages go in different queues. If we only send it to the Sseq, then refresh will be
/// unblocked once the Sseq is done processing the queries, which is too early, since we are still
/// resolving and a lot of AddProduct messages are being sent out. By adding a message to the
/// ResolutionManger's queue, the refreshing will be unblocked only after the resolving is done
/// resolving.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockRefresh {
    block: bool,
}
impl ActionT for BlockRefresh {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        if self.block {
            sseq.block_refresh += 1;
        } else {
            sseq.block_refresh -= 1;
        }
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddClass {
    pub b: Bidegree,
    pub num: usize,
}

impl ActionT for AddClass {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        sseq.set_dimension(self.b, self.num);
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddProduct {
    pub mult_b: Bidegree,
    pub source_b: Bidegree,
    pub name: String,
    pub product: Vec<Vec<u32>>,
    pub left: bool,
}

impl ActionT for AddProduct {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        sseq.add_product(
            &self.name,
            self.source_b,
            self.mult_b,
            self.left,
            &self.product,
        );
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddProductDifferential {
    pub source: AddProductType,
    pub target: AddProductType,
}

impl ActionT for AddProductDifferential {
    fn act_sseq(&self, sseq: &mut SseqWrapper) -> Option<Message> {
        self.source.act_sseq(sseq);
        self.target.act_sseq(sseq);
        sseq.add_product_differential(&self.source.name, &self.target.name);
        None
    }

    fn act_resolution(&self, resolution: &mut Resolution<CCC>) -> Option<Message> {
        self.source.act_resolution(resolution);
        self.target.act_resolution(resolution);
        None
    }

    fn to_string(&self) -> String {
        format!("{self:?}").replace("AddProductType ", "")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolving {
    pub p: fp::prime::ValidPrime,
    pub min_degree: i32,
    pub max_degree: i32,
    pub is_unit: bool,
}

impl ActionT for Resolving {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Complete {}
impl ActionT for Complete {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Construct {
    pub module_name: String,
    pub algebra_name: String,
}
impl ActionT for Construct {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConstructJson {
    pub data: String,
    pub algebra_name: String,
}
impl ActionT for ConstructJson {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolve {
    pub max_degree: i32,
}
impl ActionT for Resolve {}

// Now actions for sseq -> js
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetStructline {
    pub b: Bidegree,
    pub structlines: Vec<ProductItem>,
}
impl ActionT for SetStructline {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetDifferential {
    pub b: Bidegree,
    pub true_differentials: Vec<Vec<(Vec<u32>, Vec<u32>)>>,
    pub differentials: BiVec<Vec<Vec<u32>>>,
}
impl ActionT for SetDifferential {}

/// The `FpVector` fields are serialized as bare `Vec<u32>` (entries in the basis of the ambient F_p
/// vector space) rather than going through `FpVector`'s `Serialize` impl.
///
/// The sseq_gui web frontend reads these as flat JS arrays (see `interface/panels.js`:
/// `d[0].reduce(...)`, `d[0].indexOf(1)`, `permanentClasses.map(rowToKaTeX)`), and that frontend is
/// the only consumer, so we do the `FpVector → Vec<u32>` conversion at the `SetClass` boundary and
/// keep `FpVector`'s own serde format free to carry prime metadata for the zarr save system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetClass {
    pub b: Bidegree,
    pub state: ClassState,
    pub permanents: Vec<Vec<u32>>,
    pub classes: Vec<Vec<Vec<u32>>>,
    pub decompositions: Vec<(Vec<u32>, String, Bidegree)>,
    pub class_names: Vec<String>,
}
impl ActionT for SetClass {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetPageList {
    pub page_list: Vec<i32>,
}
impl ActionT for SetPageList {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryTable {
    pub b: Bidegree,
}
impl ActionT for QueryTable {
    fn act_resolution(&self, resolution: &mut Resolution<CCC>) -> Option<Message> {
        let module = resolution.module(self.b.s());
        if self.b.t() < module.min_degree() {
            return None;
        }
        if self.b.t() > module.max_computed_degree() {
            return None;
        }
        let dimension = module.dimension(self.b.t());
        let string = (0..dimension)
            .map(|i| module.basis_element_to_string(ModuleBasisElement::new(self.b.t(), i)))
            .join(", ");
        Some(Message {
            recipients: vec![],
            sseq: SseqChoice::Main, // This will be overwritten
            action: Action::from(QueryTableResult { b: self.b, string }),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryTableResult {
    b: Bidegree,
    string: String,
}
impl ActionT for QueryTableResult {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryBoundaryString {
    g: BidegreeGenerator,
}
impl ActionT for QueryBoundaryString {
    fn act_resolution(&self, resolution: &mut Resolution<CCC>) -> Option<Message> {
        // Ensure bidegree is defined
        let module = resolution.module(self.g.s());
        if self.g.t() < module.min_degree() {
            return None;
        }
        if self.g.t() > module.max_computed_degree() {
            return None;
        }

        let string = resolution.inner.boundary_string(self.g);
        Some(Message {
            recipients: vec![],
            sseq: SseqChoice::Main, // This will be overwritten
            action: Action::from(QueryBoundaryStringResult { g: self.g, string }),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryBoundaryStringResult {
    g: BidegreeGenerator,
    string: String,
}
impl ActionT for QueryBoundaryStringResult {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Error {
    pub message: String,
}

impl ActionT for Error {}
