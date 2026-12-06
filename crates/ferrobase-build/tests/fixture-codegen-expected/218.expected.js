'use client';

import type { ColorValue, CodegenTypes as CT, HostComponent, ImageSource, ProcessedColorValue, ViewProps } from 'react-native';
import { codegenNativeCommands, codegenNativeComponent } from 'react-native';
import type { UnsafeMixed } from '../../codegenUtils';
type StackHeaderTypeAndroid = 'small' | 'medium' | 'large';
export type StackHeaderToolbarMenuItemPressEventAndroid = Readonly<{
  id: string;
}>;
export type StackHeaderToolbarMenuGroupSelectionChangeEventAndroid = Readonly<{
  groupId: string;
  selectedIds: string[];
}>;
type StackHeaderToolbarMenuItemShowAsActionAndroid = 'always' | 'alwaysWithText' | 'ifRoom' | 'ifRoomWithText' | 'never';
type StackHeaderToolbarMenuItemTypeAndroid = 'action' | 'toggle' | 'automatic';
export interface StackHeaderToolbarMenuItemBaseAndroid {
  id: string;
  title?: string | undefined;
  titleCondensed?: string | undefined;
  tooltipText?: string | undefined;
  accessibilityLabel?: string | undefined;
  hidden?: CT.WithDefault<boolean, false>;
  disabled?: CT.WithDefault<boolean, false>;
  showAsAction?: CT.WithDefault<StackHeaderToolbarMenuItemShowAsActionAndroid, 'never'>;
  drawableIconResourceName?: string | null | undefined;
  imageIconResource?: ImageSource | null | undefined;
  iconTintColorNormal?: ProcessedColorValue | null | undefined;
  iconTintColorPressed?: ProcessedColorValue | null | undefined;
  iconTintColorFocused?: ProcessedColorValue | null | undefined;
  iconTintColorDisabled?: ProcessedColorValue | null | undefined;
}
type StackHeaderToolbarMenuItemAndroid = StackHeaderToolbarMenuItemBaseAndroid & {
  type: 'menuItem';
  groupId?: string | undefined;
  itemType?: CT.WithDefault<StackHeaderToolbarMenuItemTypeAndroid, 'automatic'>;
  initialToggleState?: CT.WithDefault<boolean, false>;
};
type StackHeaderToolbarMenuGroupAndroid = {
  groupId: string;
  singleSelection?: CT.WithDefault<boolean, false>;
};
export type StackHeaderToolbarMenuBaseAndroid = {
  groups?: StackHeaderToolbarMenuGroupAndroid[] | undefined;
  children?: StackHeaderToolbarMenuElementAndroid[] | undefined;
};
type StackHeaderToolbarMenuAndroid = StackHeaderToolbarMenuItemBaseAndroid & StackHeaderToolbarMenuBaseAndroid & {
  type: 'menu';
  menuTitle?: string | undefined;
};
export type StackHeaderToolbarMenuElementAndroid = StackHeaderToolbarMenuItemAndroid | StackHeaderToolbarMenuAndroid;
export interface NativeProps extends ViewProps {
  title?: string | undefined;
  hidden?: CT.WithDefault<boolean, false>;
  transparent?: CT.WithDefault<boolean, false>;
  backButtonHidden?: CT.WithDefault<boolean, false>;

  // Android-specific props
  type?: CT.WithDefault<StackHeaderTypeAndroid, 'small'>;
  backButtonTintColorNormal?: ColorValue | undefined;
  backButtonTintColorPressed?: ColorValue | undefined;
  backButtonTintColorFocused?: ColorValue | undefined;
  backButtonDrawableIconResourceName?: string | undefined;
  backButtonImageIconResource?: ImageSource | undefined;
  scrollFlagScroll?: CT.WithDefault<boolean, false>;
  scrollFlagEnterAlways?: CT.WithDefault<boolean, false>;
  scrollFlagEnterAlwaysCollapsed?: CT.WithDefault<boolean, false>;
  scrollFlagExitUntilCollapsed?: CT.WithDefault<boolean, false>;
  scrollFlagSnap?: CT.WithDefault<boolean, false>;
  toolbarMenu?: UnsafeMixed<StackHeaderToolbarMenuBaseAndroid> | undefined;
  toolbarMenuGroupDividerEnabled?: CT.WithDefault<boolean, false>;
  onToolbarMenuItemPress?: CT.DirectEventHandler<StackHeaderToolbarMenuItemPressEventAndroid> | undefined;
  onToolbarMenuGroupSelectionChange?: CT.DirectEventHandler<StackHeaderToolbarMenuGroupSelectionChangeEventAndroid> | undefined;
}
type ComponentType = HostComponent<NativeProps>;
export type StackHeaderToolbarMenuElementOptionsAndroid = Partial<Omit<StackHeaderToolbarMenuItemBaseAndroid, 'id'>> & {
  checked?: boolean | undefined;
  menuTitle?: string | undefined;
};
type StackHeaderToolbarMenuElementUpdateNativeAndroid = StackHeaderToolbarMenuElementOptionsAndroid & {
  id: string;
};
export interface NativeCommands {
  updateToolbarMenuElements: (viewRef: React.ComponentRef<ComponentType>, updates: StackHeaderToolbarMenuElementUpdateNativeAndroid[]) => void;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'RNSStackHeaderConfigAndroid';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSStackHeaderConfigAndroid",
  directEventTypes: {
    topToolbarMenuItemPress: {
      registrationName: "onToolbarMenuItemPress"
    },
    topToolbarMenuGroupSelectionChange: {
      registrationName: "onToolbarMenuGroupSelectionChange"
    }
  },
  validAttributes: {
    title: true,
    hidden: true,
    transparent: true,
    backButtonHidden: true,
    type: true,
    backButtonTintColorNormal: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    backButtonTintColorPressed: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    backButtonTintColorFocused: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    backButtonDrawableIconResourceName: true,
    backButtonImageIconResource: {
      process: (req => 'default' in req ? req.default : req)(require('react-native/Libraries/Image/resolveAssetSource'))
    },
    scrollFlagScroll: true,
    scrollFlagEnterAlways: true,
    scrollFlagEnterAlwaysCollapsed: true,
    scrollFlagExitUntilCollapsed: true,
    scrollFlagSnap: true,
    toolbarMenu: true,
    toolbarMenuGroupDividerEnabled: true,
    ...ConditionallyIgnoredEventHandlers({
      onToolbarMenuItemPress: true,
      onToolbarMenuGroupSelectionChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  updateToolbarMenuElements(ref, updates) {
    dispatchCommand(ref, "updateToolbarMenuElements", [updates]);
  }
};
