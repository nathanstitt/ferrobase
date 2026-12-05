'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, ColorValue, HostComponent, ViewProps } from 'react-native';

// #region General helpers

type TabSelectedEvent = Readonly<{
  selectedScreenKey: string;
  provenance: CT.Int32;
  isRepeated: boolean;
  hasTriggeredSpecialEffect: boolean;
  actionOrigin: 'user' | 'programmatic-js' | 'programmatic-native' | 'implicit';
}>;
type NavigationStateRequest = Readonly<{
  selectedScreenKey: string;
  baseProvenance: CT.Int32;
}>;
type TabSelectionRejectedEvent = Readonly<{
  selectedScreenKey: string;
  provenance: CT.Int32;
  rejectedScreenKey: string;
  rejectedBaseProvenance: CT.Int32;
  rejectionReason: 'stale' | 'repeated';
}>;
type TabSelectionPreventedEvent = Readonly<{
  selectedScreenKey: string;
  provenance: CT.Int32;
  preventedScreenKey: string;
}>;
type MoreTabSelectedEvent = Readonly<{
  selectedScreenKey: string;
  provenance: CT.Int32;
}>;
type TabsHostColorScheme = 'inherit' | 'light' | 'dark';
type LayoutDirection = 'inherit' | 'ltr' | 'rtl';

// #endregion General helpers

// #region iOS-specific helpers

type TabBarMinimizeBehavior = 'automatic' | 'never' | 'onScrollDown' | 'onScrollUp';
type TabBarControllerMode = 'automatic' | 'tabBar' | 'tabSidebar';
type TabBarSidebarPreferredPlacement = 'automatic' | 'sidebar' | 'tabBar';

// #endregion iOS-specific helpers

export interface NativeProps extends ViewProps {
  // Control
  navStateRequest: NavigationStateRequest;
  rejectStaleNavStateUpdates?: CT.WithDefault<boolean, false>;

  // Events
  onTabSelected?: CT.DirectEventHandler<TabSelectedEvent> | undefined;
  onTabSelectionRejected?: CT.DirectEventHandler<TabSelectionRejectedEvent> | undefined;
  onTabSelectionPrevented?: CT.DirectEventHandler<TabSelectionPreventedEvent> | undefined;
  onMoreTabSelected?: CT.DirectEventHandler<MoreTabSelectedEvent> | undefined;

  // General
  tabBarHidden?: CT.WithDefault<boolean, false>;
  nativeContainerBackgroundColor?: ColorValue | undefined;
  colorScheme?: CT.WithDefault<TabsHostColorScheme, 'inherit'>;

  // We can't use `direction` name for this prop as it's also used by
  // direction style View prop.
  layoutDirection?: CT.WithDefault<LayoutDirection, 'inherit'>;

  // iOS-specific props
  tabBarHiddenAnimationEnabled?: CT.WithDefault<boolean, true>;
  tabBarTintColor?: ColorValue | undefined;
  tabBarMinimizeBehavior?: CT.WithDefault<TabBarMinimizeBehavior, 'automatic'>;
  tabBarControllerMode?: CT.WithDefault<TabBarControllerMode, 'automatic'>;
  tabBarSidebarPreferredPlacement?: CT.WithDefault<TabBarSidebarPreferredPlacement, 'automatic'>;
  bottomAccessoryHidden?: CT.WithDefault<boolean, false>;
  prominentScreenKey?: string | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSTabsHostIOS';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSTabsHostIOS",
  directEventTypes: {
    topTabSelected: {
      registrationName: "onTabSelected"
    },
    topTabSelectionRejected: {
      registrationName: "onTabSelectionRejected"
    },
    topTabSelectionPrevented: {
      registrationName: "onTabSelectionPrevented"
    },
    topMoreTabSelected: {
      registrationName: "onMoreTabSelected"
    }
  },
  validAttributes: {
    navStateRequest: true,
    rejectStaleNavStateUpdates: true,
    tabBarHidden: true,
    nativeContainerBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    colorScheme: true,
    layoutDirection: true,
    tabBarHiddenAnimationEnabled: true,
    tabBarTintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    tabBarMinimizeBehavior: true,
    tabBarControllerMode: true,
    tabBarSidebarPreferredPlacement: true,
    bottomAccessoryHidden: true,
    prominentScreenKey: true,
    ...ConditionallyIgnoredEventHandlers({
      onTabSelected: true,
      onTabSelectionRejected: true,
      onTabSelectionPrevented: true,
      onMoreTabSelected: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
