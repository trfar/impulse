//! Raw taffy probes — isolate whether the flex engine itself resolves
//! flex-grow for childless leaf nodes, mirroring the List element's shape
//! (a leaf node with no children inside a column flex container).

use taffy::{style::Style, AvailableSpace, Dimension, Display, FlexDirection, Size, TaffyTree};

fn column_tree(child_style: Style) -> taffy::geometry::Size<f32> {
    let mut taffy: TaffyTree<()> = TaffyTree::new();
    let child = taffy.new_leaf(child_style).unwrap();
    let header = taffy
        .new_leaf(Style {
            size: Size {
                width: Dimension::auto(),
                height: Dimension::length(48.0),
            },
            ..Default::default()
        })
        .unwrap();
    let root = taffy
        .new_with_children(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                size: Size {
                    width: Dimension::length(1280.0),
                    height: Dimension::length(760.0),
                },
                ..Default::default()
            },
            &[header, child],
        )
        .unwrap();
    taffy
        .compute_layout(
            root,
            Size {
                width: AvailableSpace::Definite(1280.0),
                height: AvailableSpace::Definite(760.0),
            },
        )
        .unwrap();
    let layout = *taffy.layout(child).unwrap();
    layout.size
}

#[test]
fn taffy_flex_grow_leaf_fills_remaining_height() {
    // Mirrors gpui's flex_1: grow=1, shrink=1, basis=0.
    let size = column_tree(Style {
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: Dimension::length(0.0),
        ..Default::default()
    });
    assert!(
        size.height > 600.0,
        "taffy must grow a childless leaf to fill the column, got height {}",
        size.height
    );
}

#[test]
fn taffy_percent_height_leaf_resolves() {
    // Mirrors gpui's h_full: height: 100%.
    let size = column_tree(Style {
        size: Size {
            width: Dimension::auto(),
            height: Dimension::percent(1.0),
        },
        ..Default::default()
    });
    assert!(
        size.height > 600.0,
        "taffy must resolve 100% height against the column, got height {}",
        size.height
    );
}
/// Replicates gpui's exact structure: a flex-grown "page" node (padding + gap)
/// inside a sized root, containing fixed rows and a flex-grow leaf.
#[test]
fn taffy_grow_leaf_inside_flex_grown_padded_page() {
    let mut taffy: TaffyTree<()> = TaffyTree::new();

    let grow_leaf = taffy
        .new_leaf(Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Dimension::length(0.0),
            ..Default::default()
        })
        .unwrap();
    let row20 = taffy
        .new_leaf(Style {
            size: Size {
                width: Dimension::auto(),
                height: Dimension::length(20.0),
            },
            ..Default::default()
        })
        .unwrap();
    let row40 = taffy
        .new_leaf(Style {
            size: Size {
                width: Dimension::auto(),
                height: Dimension::length(40.0),
            },
            ..Default::default()
        })
        .unwrap();
    let page = taffy
        .new_with_children(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Dimension::length(0.0),
                padding: taffy::geometry::Rect {
                    top: taffy::style::LengthPercentage::length(29.0),
                    right: taffy::style::LengthPercentage::length(29.0),
                    bottom: taffy::style::LengthPercentage::length(29.0),
                    left: taffy::style::LengthPercentage::length(29.0),
                },
                gap: taffy::geometry::Size {
                    width: taffy::style::LengthPercentage::length(16.0),
                    height: taffy::style::LengthPercentage::length(16.0),
                },
                ..Default::default()
            },
            &[row40, row20, grow_leaf],
        )
        .unwrap();
    let header = taffy
        .new_leaf(Style {
            size: Size {
                width: Dimension::auto(),
                height: Dimension::length(48.0),
            },
            ..Default::default()
        })
        .unwrap();
    let root = taffy
        .new_with_children(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                size: Size {
                    width: Dimension::length(1280.0),
                    height: Dimension::length(760.0),
                },
                ..Default::default()
            },
            &[header, page],
        )
        .unwrap();

    taffy
        .compute_layout(
            root,
            Size {
                width: AvailableSpace::Definite(1280.0),
                height: AvailableSpace::Definite(760.0),
            },
        )
        .unwrap();

    let page_layout = *taffy.layout(page).unwrap();
    let grow_layout = *taffy.layout(grow_leaf).unwrap();
    eprintln!(
        "page={:?} grow_leaf={:?}",
        page_layout.size, grow_layout.size
    );
    // 760 - 48 = 712 page; -58 padding = 654 content; -40 -20 -32 gaps = 562.
    assert!(
        (grow_layout.size.height - 562.0).abs() < 1.0,
        "grow leaf inside flex-grown padded page should be 562px, got {}",
        grow_layout.size.height
    );
}
