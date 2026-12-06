'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ImageSource, ProcessedColorValue, ViewProps } from 'react-native';
import { UnsafeMixed } from '../codegenUtils';

// #region General helpers

// eslint-disable-next-line @typescript-eslint/ban-types
type GenericEmptyEvent = Readonly<{}>;

// #endregion General helpers

// #region iOS-specific helpers

// iOS-specific: SFSymbol, xcasset usage
export type IconType = 'image' | 'sfSymbol' | 'xcasset';
export type IconImageRenderingMode = 'default' | 'template' | 'original';
export type IconSymbolRenderingMode = 'default' | 'monochrome' | 'original';
export type ItemStateAppearance = {
  tabBarItemTitleFontFamily?: string | undefined;
  tabBarItemTitleFontSize?: CT.Float | undefined;
  tabBarItemTitleFontWeight?: string | undefined;
  tabBarItemTitleFontStyle?: string | undefined;
  tabBarItemTitleFontColor?: ProcessedColorValue | null | undefined;
  tabBarItemTitlePositionAdjustment?: {
    horizontal?: CT.Float | undefined;
    vertical?: CT.Float | undefined;
  } | undefined;
  tabBarItemIconColor?: ProcessedColorValue | null | undefined;
  tabBarItemBadgeBackgroundColor?: ProcessedColorValue | null | undefined;
};
export type ItemAppearance = {
  normal?: ItemStateAppearance | undefined;
  selected?: ItemStateAppearance | undefined;
  focused?: ItemStateAppearance | undefined;
  disabled?: ItemStateAppearance | undefined;
};
export type Appearance = {
  stacked?: ItemAppearance | undefined;
  inline?: ItemAppearance | undefined;
  compactInline?: ItemAppearance | undefined;
  tabBarBackgroundColor?: ProcessedColorValue | null | undefined;
  tabBarShadowColor?: ProcessedColorValue | null | undefined;
  tabBarBlurEffect?: CT.WithDefault<BlurEffect, 'systemDefault'>;
};
type BlurEffect = 'none' | 'systemDefault' | 'extraLight' | 'light' | 'dark' | 'regular' | 'prominent' | 'systemUltraThinMaterial' | 'systemThinMaterial' | 'systemMaterial' | 'systemThickMaterial' | 'systemChromeMaterial' | 'systemUltraThinMaterialLight' | 'systemThinMaterialLight' | 'systemMaterialLight' | 'systemThickMaterialLight' | 'systemChromeMaterialLight' | 'systemUltraThinMaterialDark' | 'systemThinMaterialDark' | 'systemMaterialDark' | 'systemThickMaterialDark' | 'systemChromeMaterialDark';
type Orientation = 'inherit' | 'all' | 'allButUpsideDown' | 'portrait' | 'portraitUp' | 'portraitDown' | 'landscape' | 'landscapeLeft' | 'landscapeRight';
type SystemItem = 'none' | 'bookmarks' | 'contacts' | 'downloads' | 'favorites' | 'featured' | 'history' | 'more' | 'mostRecent' | 'mostViewed' | 'recents' | 'search' | 'topRated';
type TabRole = 'none' | 'search';
type UserInterfaceStyle = 'unspecified' | 'light' | 'dark';

// #endregion iOS-specific helpers

export interface NativeProps extends ViewProps {
  // Events
  onWillAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onWillDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;

  // Control
  screenKey: string;
  preventNativeSelection?: CT.WithDefault<boolean, false>;

  // General
  title?: string | undefined | null;
  badgeValue?: string | undefined;
  orientation?: CT.WithDefault<Orientation, 'inherit'>;

  // Accessibility
  tabBarItemTestID?: string | undefined;
  tabBarItemAccessibilityLabel?: string | undefined;

  // Effects
  specialEffects?: {
    repeatedTabSelection?: {
      popToRoot?: CT.WithDefault<boolean, true>;
      scrollToTop?: CT.WithDefault<boolean, true>;
    } | undefined;
  } | undefined;

  // iOS-specific props
  // Tab config
  isTitleUndefined?: CT.WithDefault<boolean, true>;
  systemItem?: CT.WithDefault<SystemItem, 'none'>;
  tabRole?: CT.WithDefault<TabRole, 'none'>;
  automaticallyActivatesSearch?: CT.WithDefault<boolean, false>;

  // Appearance
  standardAppearance?: UnsafeMixed<Appearance> | undefined;
  scrollEdgeAppearance?: UnsafeMixed<Appearance> | undefined;

  // Icons
  iconType?: CT.WithDefault<IconType, 'sfSymbol'>;
  iconImageRenderingMode?: CT.WithDefault<IconImageRenderingMode, 'default'>;
  iconSymbolRenderingMode?: CT.WithDefault<IconSymbolRenderingMode, 'default'>;
  iconImageSource?: ImageSource | undefined;
  iconResourceName?: string | undefined;
  selectedIconImageRenderingMode?: CT.WithDefault<IconImageRenderingMode, 'default'>;
  selectedIconSymbolRenderingMode?: CT.WithDefault<IconSymbolRenderingMode, 'default'>;
  selectedIconImageSource?: ImageSource | undefined;
  selectedIconResourceName?: string | undefined;

  // ScrollView interactions
  overrideScrollViewContentInsetAdjustmentBehavior?: CT.WithDefault<boolean, true>;
  // Experimental
  userInterfaceStyle?: CT.WithDefault<UserInterfaceStyle, 'unspecified'>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSTabsScreenIOS';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSTabsScreenIOS",
  directEventTypes: {
    topWillAppear: {
      registrationName: "onWillAppear"
    },
    topDidAppear: {
      registrationName: "onDidAppear"
    },
    topWillDisappear: {
      registrationName: "onWillDisappear"
    },
    topDidDisappear: {
      registrationName: "onDidDisappear"
    }
  },
  validAttributes: {
    screenKey: true,
    preventNativeSelection: true,
    title: true,
    badgeValue: true,
    orientation: true,
    tabBarItemTestID: true,
    tabBarItemAccessibilityLabel: true,
    specialEffects: true,
    isTitleUndefined: true,
    systemItem: true,
    tabRole: true,
    automaticallyActivatesSearch: true,
    standardAppearance: true,
    scrollEdgeAppearance: true,
    iconType: true,
    iconImageRenderingMode: true,
    iconSymbolRenderingMode: true,
    iconImageSource: {
      process: (req => 'default' in req ? req.default : req)(require('react-native/Libraries/Image/resolveAssetSource'))
    },
    iconResourceName: true,
    selectedIconImageRenderingMode: true,
    selectedIconSymbolRenderingMode: true,
    selectedIconImageSource: {
      process: (req => 'default' in req ? req.default : req)(require('react-native/Libraries/Image/resolveAssetSource'))
    },
    selectedIconResourceName: true,
    overrideScrollViewContentInsetAdjustmentBehavior: true,
    userInterfaceStyle: true,
    ...ConditionallyIgnoredEventHandlers({
      onWillAppear: true,
      onDidAppear: true,
      onWillDisappear: true,
      onDidDisappear: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
